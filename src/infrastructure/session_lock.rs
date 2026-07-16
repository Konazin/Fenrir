use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

use thiserror::Error;

use crate::{domain::session::valid_session_id, infrastructure::session_journal::SessionJournal};

#[derive(Debug, Error)]
pub enum SessionLockError {
    #[error("invalid session id for lock")]
    InvalidSessionId,
    #[error("unsafe session lock path {path}: {reason}")]
    Unsafe { path: PathBuf, reason: String },
    #[error("session {0} is already controlled by another Fenrir instance")]
    Contended(String),
    #[error("failed to operate session lock {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

#[derive(Debug)]
pub struct SessionLock {
    file: File,
    path: PathBuf,
}

impl SessionLock {
    pub fn acquire(journal: &SessionJournal, session_id: &str) -> Result<Self, SessionLockError> {
        if !valid_session_id(session_id) {
            return Err(SessionLockError::InvalidSessionId);
        }
        let directory = journal.directory().join("locks");
        create_or_validate_lock_directory(&directory, journal.owner_uid())?;
        let path = directory.join(format!("{session_id}.lock"));
        if let Ok(metadata) = path.symlink_metadata() {
            validate_lock_metadata(&path, &metadata, journal.owner_uid())?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|source| SessionLockError::Io {
                path: path.clone(),
                source,
            })?;
        validate_lock_metadata(
            &path,
            &file.metadata().map_err(|source| SessionLockError::Io {
                path: path.clone(),
                source,
            })?,
            journal.owner_uid(),
        )?;
        // SAFETY: flock only observes the valid file descriptor owned by `file`.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            let source = io::Error::last_os_error();
            if source
                .raw_os_error()
                .is_some_and(|code| code == libc::EWOULDBLOCK || code == libc::EAGAIN)
            {
                return Err(SessionLockError::Contended(session_id.to_owned()));
            }
            return Err(SessionLockError::Io { path, source });
        }
        file.set_len(0).map_err(|source| SessionLockError::Io {
            path: path.clone(),
            source,
        })?;
        file.seek(SeekFrom::Start(0))
            .and_then(|_| writeln!(file, "pid={} session={session_id}", std::process::id()))
            .and_then(|_| file.sync_data())
            .map_err(|source| SessionLockError::Io {
                path: path.clone(),
                source,
            })?;
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        // SAFETY: the descriptor remains valid until the File field is dropped.
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn create_or_validate_lock_directory(path: &Path, uid: u32) -> Result<(), SessionLockError> {
    match path.symlink_metadata() {
        Ok(metadata) => validate_directory(path, &metadata, uid),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|source| SessionLockError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|source| {
                SessionLockError::Io {
                    path: path.to_path_buf(),
                    source,
                }
            })?;
            let metadata = path
                .symlink_metadata()
                .map_err(|source| SessionLockError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            validate_directory(path, &metadata, uid)
        }
        Err(source) => Err(SessionLockError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn validate_directory(
    path: &Path,
    metadata: &fs::Metadata,
    uid: u32,
) -> Result<(), SessionLockError> {
    let reason = if metadata.file_type().is_symlink() {
        Some("symbolic links are not allowed")
    } else if !metadata.is_dir() {
        Some("lock parent is not a directory")
    } else if metadata.uid() != uid {
        Some("lock directory belongs to another UID")
    } else if metadata.mode() & 0o077 != 0 {
        Some("lock directory permissions are not private")
    } else {
        None
    };
    reason.map_or(Ok(()), |reason| {
        Err(SessionLockError::Unsafe {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        })
    })
}

fn validate_lock_metadata(
    path: &Path,
    metadata: &fs::Metadata,
    uid: u32,
) -> Result<(), SessionLockError> {
    let reason = if metadata.file_type().is_symlink() {
        Some("symbolic links are not allowed")
    } else if !metadata.is_file() {
        Some("lock is not a regular file")
    } else if metadata.uid() != uid {
        Some("lock belongs to another UID")
    } else if metadata.mode() & 0o077 != 0 {
        Some("lock permissions are not private")
    } else {
        None
    };
    reason.map_or(Ok(()), |reason| {
        Err(SessionLockError::Unsafe {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        })
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::tempdir;

    use super::{SessionLock, SessionLockError};
    use crate::infrastructure::session_journal::{current_effective_uid, SessionJournal};

    #[test]
    fn lock_is_exclusive_released_and_rejects_symlink() {
        let temp = tempdir().expect("tempdir");
        let journal = SessionJournal::at(
            temp.path().join("sessions"),
            current_effective_uid().expect("uid"),
        )
        .expect("journal");
        let first = SessionLock::acquire(&journal, "fenrir-lock-test").expect("first lock");
        assert!(matches!(
            SessionLock::acquire(&journal, "fenrir-lock-test"),
            Err(SessionLockError::Contended(_))
        ));
        drop(first);
        drop(SessionLock::acquire(&journal, "fenrir-lock-test").expect("released lock"));

        let path = journal.directory().join("locks/fenrir-symlink.lock");
        symlink("/tmp", &path).expect("symlink fixture");
        assert!(matches!(
            SessionLock::acquire(&journal, "fenrir-symlink"),
            Err(SessionLockError::Unsafe { .. })
        ));
    }
}

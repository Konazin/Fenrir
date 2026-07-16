use std::{
    collections::VecDeque,
    env, fs, io,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use thiserror::Error;

use crate::{
    config::JournalRetentionConfig,
    domain::session::{valid_session_id, GameSession},
};

pub const JOURNAL_FORMAT: &str = "FENRIR_JOURNAL_V1";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static LAST_WRITE_DURATION_MS: AtomicU64 = AtomicU64::new(0);

pub fn last_journal_write_duration_ms() -> u64 {
    LAST_WRITE_DURATION_MS.load(Ordering::Relaxed)
}

#[derive(Debug, Error)]
pub enum JournalError {
    #[error("unsafe journal directory {path}: {reason}")]
    UnsafeDirectory { path: PathBuf, reason: String },
    #[error("unsafe journal file {path}: {reason}")]
    UnsafeFile { path: PathBuf, reason: String },
    #[error("invalid session id")]
    InvalidSessionId,
    #[error("session owner UID {actual} does not match journal UID {expected}")]
    SessionOwnerMismatch { expected: u32, actual: u32 },
    #[error("journal I/O failed for {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to serialize session: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("failed to parse session journal: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("session journal is corrupted: {0}")]
    Corrupted(String),
    #[error("checkpoint sequence regressed: last={last}, requested={requested}")]
    SequenceRegression { last: u64, requested: u64 },
}

pub trait JournalPersistence: Send + Sync {
    fn persist(&self, session: &GameSession) -> Result<PathBuf, JournalError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionFault {
    DiskFull,
    SyncTemporary,
    Rename,
    CrashBeforeRename,
    CrashAfterRename,
    SyncDirectory,
}

#[derive(Debug, Clone)]
pub struct SessionJournal {
    directory: PathBuf,
    owner_uid: u32,
    retention: JournalRetentionConfig,
    compaction_faults: Arc<Mutex<VecDeque<CompactionFault>>>,
}

impl SessionJournal {
    pub fn discover() -> Result<Self, JournalError> {
        let owner_uid = current_effective_uid()?;
        if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
            if validate_existing_directory(&runtime, owner_uid, false).is_ok() {
                let fenrir = runtime.join("fenrir");
                let sessions = fenrir.join("sessions");
                if create_or_validate_directory(&fenrir, owner_uid).is_ok()
                    && create_or_validate_directory(&sessions, owner_uid).is_ok()
                {
                    return Ok(Self {
                        directory: sessions,
                        owner_uid,
                        retention: JournalRetentionConfig::default(),
                        compaction_faults: Arc::new(Mutex::new(VecDeque::new())),
                    });
                }
            }
        }

        let fallback = PathBuf::from(format!("/tmp/fenrir-{owner_uid}"));
        create_or_validate_directory(&fallback, owner_uid)?;
        let sessions = fallback.join("sessions");
        create_or_validate_directory(&sessions, owner_uid)?;
        Ok(Self {
            directory: sessions,
            owner_uid,
            retention: JournalRetentionConfig::default(),
            compaction_faults: Arc::new(Mutex::new(VecDeque::new())),
        })
    }

    pub fn at(directory: PathBuf, owner_uid: u32) -> Result<Self, JournalError> {
        create_or_validate_directory(&directory, owner_uid)?;
        Ok(Self {
            directory,
            owner_uid,
            retention: JournalRetentionConfig::default(),
            compaction_faults: Arc::new(Mutex::new(VecDeque::new())),
        })
    }

    pub fn with_retention(mut self, retention: JournalRetentionConfig) -> Self {
        self.retention = retention;
        self
    }

    pub fn inject_compaction_fault(&self, fault: CompactionFault) {
        self.compaction_faults
            .lock()
            .expect("compaction fault mutex")
            .push_back(fault);
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn owner_uid(&self) -> u32 {
        self.owner_uid
    }

    pub fn save(&self, session: &GameSession) -> Result<PathBuf, JournalError> {
        let sequence = self
            .last_sequence(&session.id)?
            .unwrap_or(0)
            .saturating_add(1);
        self.save_checkpoint(sequence, session)
    }

    pub fn save_checkpoint(
        &self,
        sequence: u64,
        session: &GameSession,
    ) -> Result<PathBuf, JournalError> {
        let started = Instant::now();
        if !valid_session_id(&session.id) {
            return Err(JournalError::InvalidSessionId);
        }
        if session.owner_uid != self.owner_uid {
            return Err(JournalError::SessionOwnerMismatch {
                expected: self.owner_uid,
                actual: session.owner_uid,
            });
        }
        validate_existing_directory(&self.directory, self.owner_uid, true)?;

        let destination = self.session_path(&session.id)?;
        if destination.symlink_metadata().is_ok() {
            validate_existing_file(&destination, self.owner_uid)?;
        }
        self.validate_checkpoint_tail(&session.id)?;
        let last = self.last_sequence(&session.id)?.unwrap_or(0);
        if sequence <= last {
            return Err(JournalError::SequenceRegression {
                last,
                requested: sequence,
            });
        }
        let serialized = toml::to_string_pretty(session)?;
        self.append_checkpoint(&session.id, sequence, serialized.as_bytes())?;
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temporary = self.directory.join(format!(
            ".{}.{}.{}.tmp",
            session.id,
            std::process::id(),
            counter
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|source| JournalError::Io {
                path: temporary.clone(),
                source,
            })?;
        let write_result = file
            .write_all(serialized.as_bytes())
            .and_then(|()| file.sync_all());
        if let Err(source) = write_result {
            let _ = fs::remove_file(&temporary);
            return Err(JournalError::Io {
                path: temporary,
                source,
            });
        }
        fs::rename(&temporary, &destination).map_err(|source| JournalError::Io {
            path: destination.clone(),
            source,
        })?;
        fs::File::open(&self.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| JournalError::Io {
                path: self.directory.clone(),
                source,
            })?;
        LAST_WRITE_DURATION_MS.store(
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
        self.maybe_compact(&session.id)?;
        Ok(destination)
    }

    pub fn load(&self, session_id: &str) -> Result<GameSession, JournalError> {
        if let Some((_, session)) = self.load_last_valid_checkpoint(session_id)? {
            return self.validate_loaded_session(session_id, session);
        }
        let path = self.session_path(session_id)?;
        validate_existing_file(&path, self.owner_uid)?;
        let source = fs::read_to_string(&path).map_err(|source| JournalError::Io {
            path: path.clone(),
            source,
        })?;
        let session: GameSession = toml::from_str(&source)?;
        self.validate_loaded_session(session_id, session)
    }

    pub fn last_sequence(&self, session_id: &str) -> Result<Option<u64>, JournalError> {
        Ok(self
            .scan_checkpoints(session_id)?
            .map(|(sequence, _)| sequence))
    }

    pub fn checkpoint_count(&self, session_id: &str) -> Result<usize, JournalError> {
        Ok(self.read_checkpoint_records(session_id, false)?.len())
    }

    pub fn compact(&self, session_id: &str) -> Result<bool, JournalError> {
        self.validate_checkpoint_tail(session_id)?;
        let records = self.read_checkpoint_records(session_id, true)?;
        if records.len() <= self.retention.keep_recent_checkpoints {
            return Ok(false);
        }
        let minimum_start = records
            .len()
            .saturating_sub(self.retention.keep_recent_checkpoints);
        let size_limit = self.retention.max_file_size_mb.saturating_mul(1_048_576);
        let mut retained_start = records.len() - 1;
        let mut retained_size =
            checkpoint_line(records[retained_start].0, &records[retained_start].1).len() as u64;
        while retained_start > minimum_start {
            let candidate = checkpoint_line(
                records[retained_start - 1].0,
                &records[retained_start - 1].1,
            )
            .len() as u64;
            if retained_size.saturating_add(candidate) > size_limit {
                break;
            }
            retained_start -= 1;
            retained_size = retained_size.saturating_add(candidate);
        }
        let retained = &records[retained_start..];
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temporary = self.directory.join(format!(
            ".{session_id}.compact.{}.{}.tmp",
            std::process::id(),
            counter
        ));
        let destination = self.checkpoint_path(session_id)?;
        let fault = self
            .compaction_faults
            .lock()
            .expect("compaction fault mutex")
            .pop_front();
        if fault == Some(CompactionFault::DiskFull) {
            return Err(injected_io(
                &temporary,
                io::ErrorKind::StorageFull,
                "injected disk full",
            ));
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|source| JournalError::Io {
                path: temporary.clone(),
                source,
            })?;
        for (sequence, payload) in retained {
            file.write_all(checkpoint_line(*sequence, payload).as_bytes())
                .map_err(|source| JournalError::Io {
                    path: temporary.clone(),
                    source,
                })?;
        }
        if fault == Some(CompactionFault::SyncTemporary) {
            return Err(injected_io(
                &temporary,
                io::ErrorKind::Other,
                "injected temporary sync failure",
            ));
        }
        file.sync_all().map_err(|source| JournalError::Io {
            path: temporary.clone(),
            source,
        })?;
        drop(file);
        if fault == Some(CompactionFault::CrashBeforeRename) {
            return Err(JournalError::Corrupted(
                "injected crash before compaction rename; old journal preserved".to_owned(),
            ));
        }
        if fault == Some(CompactionFault::Rename) {
            return Err(injected_io(
                &destination,
                io::ErrorKind::Other,
                "injected rename failure",
            ));
        }
        fs::rename(&temporary, &destination).map_err(|source| JournalError::Io {
            path: destination.clone(),
            source,
        })?;
        if fault == Some(CompactionFault::CrashAfterRename) {
            return Err(JournalError::Corrupted(
                "injected crash after compaction rename; replacement is independently valid"
                    .to_owned(),
            ));
        }
        if fault == Some(CompactionFault::SyncDirectory) {
            return Err(injected_io(
                &self.directory,
                io::ErrorKind::Other,
                "injected directory sync failure",
            ));
        }
        fs::File::open(&self.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| JournalError::Io {
                path: self.directory.clone(),
                source,
            })?;
        let verified = self.read_checkpoint_records(session_id, true)?;
        let expected_sequence = retained.last().map(|(sequence, _)| *sequence);
        anyhow_sequence_verify(
            verified.last().map(|(sequence, _)| *sequence),
            expected_sequence,
        )?;
        Ok(true)
    }

    fn maybe_compact(&self, session_id: &str) -> Result<(), JournalError> {
        if !self.retention.enabled {
            return Ok(());
        }
        let path = self.checkpoint_path(session_id)?;
        let records = self.read_checkpoint_records(session_id, true)?;
        let size_limit = self.retention.max_file_size_mb.saturating_mul(1_048_576);
        let size = path
            .metadata()
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        if records.len() >= self.retention.compact_after_checkpoints
            || records.len() >= self.retention.max_checkpoints
            || size >= size_limit
        {
            self.compact(session_id)?;
        }
        Ok(())
    }

    fn validate_loaded_session(
        &self,
        session_id: &str,
        session: GameSession,
    ) -> Result<GameSession, JournalError> {
        if session.id != session_id {
            return Err(JournalError::Corrupted(
                "session id does not match the filename".to_owned(),
            ));
        }
        if session.owner_uid != self.owner_uid {
            return Err(JournalError::SessionOwnerMismatch {
                expected: self.owner_uid,
                actual: session.owner_uid,
            });
        }
        Ok(session)
    }

    fn load_last_valid_checkpoint(
        &self,
        session_id: &str,
    ) -> Result<Option<(u64, GameSession)>, JournalError> {
        let Some((sequence, payload)) = self.scan_checkpoints(session_id)? else {
            return Ok(None);
        };
        let source = String::from_utf8(payload)
            .map_err(|_| JournalError::Corrupted("checkpoint payload is not UTF-8".to_owned()))?;
        let session = toml::from_str(&source)?;
        Ok(Some((sequence, session)))
    }

    fn scan_checkpoints(&self, session_id: &str) -> Result<Option<(u64, Vec<u8>)>, JournalError> {
        Ok(self
            .read_checkpoint_records(session_id, false)?
            .into_iter()
            .last())
    }

    fn read_checkpoint_records(
        &self,
        session_id: &str,
        strict: bool,
    ) -> Result<Vec<(u64, Vec<u8>)>, JournalError> {
        let path = self.checkpoint_path(session_id)?;
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(JournalError::Io { path, source }),
        };
        let mut valid = Vec::new();
        let mut previous = 0_u64;
        for raw in source.split_inclusive('\n') {
            if !raw.ends_with('\n') {
                if strict {
                    return Err(JournalError::Corrupted(
                        "checkpoint journal has a truncated tail; preserving it for analysis"
                            .to_owned(),
                    ));
                }
                break;
            }
            let line = raw.trim_end_matches('\n');
            let Some((sequence, payload)) = parse_checkpoint_line(line) else {
                if strict {
                    return Err(JournalError::Corrupted(
                        "checkpoint journal has an invalid checksum or record".to_owned(),
                    ));
                }
                break;
            };
            if sequence <= previous {
                if strict {
                    return Err(JournalError::SequenceRegression {
                        last: previous,
                        requested: sequence,
                    });
                }
                break;
            }
            previous = sequence;
            valid.push((sequence, payload));
        }
        if valid.is_empty() && !source.is_empty() {
            return Err(JournalError::Corrupted(format!(
                "{} contains no valid checkpoint",
                path.display()
            )));
        }
        Ok(valid)
    }

    fn append_checkpoint(
        &self,
        session_id: &str,
        sequence: u64,
        payload: &[u8],
    ) -> Result<(), JournalError> {
        let path = self.checkpoint_path(session_id)?;
        if path.symlink_metadata().is_ok() {
            validate_existing_file(&path, self.owner_uid)?;
        }
        let line = checkpoint_line(sequence, payload);
        let mut file = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)
            .map_err(|source| JournalError::Io {
                path: path.clone(),
                source,
            })?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|source| JournalError::Io { path, source })
    }

    fn validate_checkpoint_tail(&self, session_id: &str) -> Result<(), JournalError> {
        let path = self.checkpoint_path(session_id)?;
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(source) => return Err(JournalError::Io { path, source }),
        };
        let mut previous = 0_u64;
        if !source.is_empty() && !source.ends_with('\n') {
            return Err(JournalError::Corrupted(
                "checkpoint journal has a truncated tail; preserving it for analysis".to_owned(),
            ));
        }
        for line in source.lines() {
            let Some((sequence, _)) = parse_checkpoint_line(line) else {
                return Err(JournalError::Corrupted(
                    "checkpoint journal has an invalid checksum or record".to_owned(),
                ));
            };
            if sequence <= previous {
                return Err(JournalError::SequenceRegression {
                    last: previous,
                    requested: sequence,
                });
            }
            previous = sequence;
        }
        Ok(())
    }

    pub fn list_session_ids(&self) -> Result<Vec<String>, JournalError> {
        validate_existing_directory(&self.directory, self.owner_uid, true)?;
        let entries = fs::read_dir(&self.directory).map_err(|source| JournalError::Io {
            path: self.directory.clone(),
            source,
        })?;
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| JournalError::Io {
                path: self.directory.clone(),
                source,
            })?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("toml") {
                continue;
            }
            validate_existing_file(&path, self.owner_uid)?;
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if valid_session_id(id) {
                ids.push(id.to_owned());
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    fn session_path(&self, session_id: &str) -> Result<PathBuf, JournalError> {
        if !valid_session_id(session_id) {
            return Err(JournalError::InvalidSessionId);
        }
        Ok(self.directory.join(format!("{session_id}.toml")))
    }

    fn checkpoint_path(&self, session_id: &str) -> Result<PathBuf, JournalError> {
        if !valid_session_id(session_id) {
            return Err(JournalError::InvalidSessionId);
        }
        Ok(self.directory.join(format!("{session_id}.checkpoints")))
    }
}

impl JournalPersistence for SessionJournal {
    fn persist(&self, session: &GameSession) -> Result<PathBuf, JournalError> {
        self.save(session)
    }
}

fn checksum(payload: &[u8]) -> u64 {
    let mut value = 0xcbf29ce484222325_u64;
    for byte in payload {
        value ^= u64::from(*byte);
        value = value.wrapping_mul(0x100000001b3);
    }
    value
}

fn checkpoint_line(sequence: u64, payload: &[u8]) -> String {
    let checksum = checksum(payload);
    format!(
        "{JOURNAL_FORMAT} {sequence} {checksum:016x} {}\n",
        hex_encode(payload)
    )
}

fn hex_encode(payload: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(payload.len() * 2);
    for byte in payload {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    encoded
}

fn parse_checkpoint_line(line: &str) -> Option<(u64, Vec<u8>)> {
    let mut fields = line.split_whitespace();
    if fields.next()? != JOURNAL_FORMAT {
        return None;
    }
    let sequence = fields.next()?.parse::<u64>().ok()?;
    let expected = u64::from_str_radix(fields.next()?, 16).ok()?;
    let encoded = fields.next()?;
    if fields.next().is_some() || encoded.len() % 2 != 0 {
        return None;
    }
    let mut payload = Vec::with_capacity(encoded.len() / 2);
    for index in (0..encoded.len()).step_by(2) {
        payload.push(u8::from_str_radix(&encoded[index..index + 2], 16).ok()?);
    }
    (checksum(&payload) == expected).then_some((sequence, payload))
}

fn injected_io(path: &Path, kind: io::ErrorKind, message: &str) -> JournalError {
    JournalError::Io {
        path: path.to_path_buf(),
        source: io::Error::new(kind, message),
    }
}

fn anyhow_sequence_verify(actual: Option<u64>, expected: Option<u64>) -> Result<(), JournalError> {
    if actual == expected && actual.is_some() {
        Ok(())
    } else {
        Err(JournalError::Corrupted(format!(
            "compacted journal verification failed: expected {expected:?}, found {actual:?}"
        )))
    }
}

pub fn current_effective_uid() -> Result<u32, JournalError> {
    let path = PathBuf::from("/proc/self/status");
    let source = fs::read_to_string(&path).map_err(|source| JournalError::Io {
        path: path.clone(),
        source,
    })?;
    source
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|values| values.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| JournalError::UnsafeFile {
            path,
            reason: "cannot determine effective UID".to_owned(),
        })
}

fn create_or_validate_directory(path: &Path, owner_uid: u32) -> Result<(), JournalError> {
    match path.symlink_metadata() {
        Ok(_) => validate_existing_directory(path, owner_uid, true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(path) {
                Ok(()) => validate_existing_directory(path, owner_uid, true),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    validate_existing_directory(path, owner_uid, true)
                }
                Err(source) => Err(JournalError::Io {
                    path: path.to_path_buf(),
                    source,
                }),
            }
        }
        Err(source) => Err(JournalError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn validate_existing_directory(
    path: &Path,
    owner_uid: u32,
    require_private: bool,
) -> Result<(), JournalError> {
    let metadata = path.symlink_metadata().map_err(|source| JournalError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let reason = if metadata.file_type().is_symlink() {
        Some("symbolic links are not allowed")
    } else if !metadata.is_dir() {
        Some("path is not a directory")
    } else if metadata.uid() != owner_uid {
        Some("directory belongs to another UID")
    } else if require_private && metadata.mode() & 0o077 != 0 {
        Some("directory permissions are not private")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(JournalError::UnsafeDirectory {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        }),
        None => Ok(()),
    }
}

fn validate_existing_file(path: &Path, owner_uid: u32) -> Result<(), JournalError> {
    let metadata = path.symlink_metadata().map_err(|source| JournalError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let reason = if metadata.file_type().is_symlink() {
        Some("symbolic links are not allowed")
    } else if !metadata.is_file() {
        Some("path is not a regular file")
    } else if metadata.uid() != owner_uid {
        Some("journal belongs to another UID")
    } else if metadata.mode() & 0o077 != 0 {
        Some("journal permissions are not private")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(JournalError::UnsafeFile {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        }),
        None => Ok(()),
    }
}

pub fn generate_session_id(prefix: &str) -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{timestamp}-{counter}", std::process::id())
}

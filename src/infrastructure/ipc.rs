use std::{
    env, fs, io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

use crate::domain::ipc::MAX_IPC_PAYLOAD_BYTES;

pub fn runtime_directory() -> Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let (base, fallback) = match env::var_os("XDG_RUNTIME_DIR") {
        Some(path) => (PathBuf::from(path), false),
        None => (PathBuf::from(format!("/tmp/fenrir-{uid}")), true),
    };
    if fallback && !base.exists() {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&base)
            .with_context(|| format!("cannot create fallback runtime base {}", base.display()))?;
    }
    validate_base(&base, uid)?;
    let directory = base.join("fenrir");
    if !directory.exists() {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .with_context(|| format!("cannot create {}", directory.display()))?;
    }
    validate_private_directory(&directory, uid)?;
    Ok(directory)
}

pub fn socket_path() -> Result<PathBuf> {
    Ok(runtime_directory()?.join("fenrir.sock"))
}

pub fn validate_private_directory(path: &Path, uid: u32) -> Result<()> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| format!("cannot inspect {}", path.display()))?;
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        bail!("IPC directory is not a real directory");
    }
    if metadata.uid() != uid {
        bail!("IPC directory owner does not match daemon UID");
    }
    if metadata.mode() & 0o077 != 0 {
        bail!("IPC directory must not grant group/other permissions");
    }
    Ok(())
}

fn validate_base(path: &Path, uid: u32) -> Result<()> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| format!("cannot inspect runtime base {}", path.display()))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        bail!("runtime base is not a real directory");
    }
    if metadata.uid() != uid {
        bail!("runtime base owner does not match daemon UID");
    }
    Ok(())
}

pub fn secure_socket_file(path: &Path) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let metadata = path.symlink_metadata()?;
    let uid = unsafe { libc::geteuid() };
    if !metadata.file_type().is_socket() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        bail!("created IPC socket failed owner/type/mode validation");
    }
    Ok(())
}

pub fn authorize_peer_uid(expected: u32, actual: u32) -> Result<()> {
    if expected != actual {
        bail!("IPC peer UID {actual} does not match daemon UID {expected}");
    }
    Ok(())
}

pub async fn read_frame(stream: &mut UnixStream) -> Result<Vec<u8>> {
    let length = stream
        .read_u32()
        .await
        .context("cannot read IPC frame length")? as usize;
    if length == 0 || length > MAX_IPC_PAYLOAD_BYTES {
        bail!("IPC payload length {length} is outside 1..={MAX_IPC_PAYLOAD_BYTES}");
    }
    let mut payload = vec![0; length];
    stream
        .read_exact(&mut payload)
        .await
        .context("cannot read complete IPC frame")?;
    Ok(payload)
}

pub async fn write_frame(stream: &mut UnixStream, payload: &[u8]) -> Result<()> {
    if payload.is_empty() || payload.len() > MAX_IPC_PAYLOAD_BYTES {
        bail!("IPC response is outside the bounded payload size");
    }
    stream.write_u32(payload.len() as u32).await?;
    stream.write_all(payload).await?;
    stream.flush().await?;
    Ok(())
}

pub fn remove_stale_socket(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(metadata) => {
            if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() } {
                bail!("refusing to replace unsafe existing socket path");
            }
            fs::remove_file(path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{authorize_peer_uid, read_frame, write_frame};
    use tokio::io::AsyncWriteExt;

    #[test]
    fn peer_uid_must_match() {
        assert!(authorize_peer_uid(1000, 1000).is_ok());
        assert!(authorize_peer_uid(1000, 1001).is_err());
    }

    #[tokio::test]
    async fn frame_round_trip_is_length_prefixed() {
        let (left, right) = std::os::unix::net::UnixStream::pair().unwrap();
        left.set_nonblocking(true).unwrap();
        right.set_nonblocking(true).unwrap();
        let mut left = tokio::net::UnixStream::from_std(left).unwrap();
        let mut right = tokio::net::UnixStream::from_std(right).unwrap();
        write_frame(&mut left, br#"{"version":"FENRIR_IPC_V1"}"#)
            .await
            .unwrap();
        assert_eq!(
            read_frame(&mut right).await.unwrap(),
            br#"{"version":"FENRIR_IPC_V1"}"#
        );
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected_before_allocation() {
        let (left, right) = std::os::unix::net::UnixStream::pair().unwrap();
        left.set_nonblocking(true).unwrap();
        right.set_nonblocking(true).unwrap();
        let mut left = tokio::net::UnixStream::from_std(left).unwrap();
        let mut right = tokio::net::UnixStream::from_std(right).unwrap();
        left.write_u32((super::MAX_IPC_PAYLOAD_BYTES + 1) as u32)
            .await
            .unwrap();
        assert!(read_frame(&mut right)
            .await
            .unwrap_err()
            .to_string()
            .contains("outside"));
    }

    #[tokio::test]
    async fn incomplete_frame_can_be_timed_out() {
        let (left, right) = std::os::unix::net::UnixStream::pair().unwrap();
        left.set_nonblocking(true).unwrap();
        right.set_nonblocking(true).unwrap();
        let _left = tokio::net::UnixStream::from_std(left).unwrap();
        let mut right = tokio::net::UnixStream::from_std(right).unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), read_frame(&mut right))
                .await
                .is_err()
        );
    }
}

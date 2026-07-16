use std::{
    env, fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{bail, Context, Result};

use crate::cli::ServiceCommand;

const UNIT_NAME: &str = "fenrir-daemon.service";
const UNIT_TEMPLATE: &str = include_str!("../../systemd/fenrir-daemon.service");

pub fn command(command: ServiceCommand) -> Result<()> {
    match command {
        ServiceCommand::Install => {
            let executable = env::current_exe().context("cannot resolve the Fenrir executable")?;
            let path = install_at(&user_unit_directory()?, &executable)?;
            systemctl(&["daemon-reload"])?;
            println!("installed {}", path.display());
            println!("the service was not enabled or started");
            Ok(())
        }
        ServiceCommand::Uninstall => {
            let _ = systemctl_allow_inactive(&["stop", UNIT_NAME]);
            let path = uninstall_at(&user_unit_directory()?)?;
            systemctl(&["daemon-reload"])?;
            println!("removed {}", path.display());
            Ok(())
        }
        ServiceCommand::Start => systemctl(&["start", UNIT_NAME]),
        ServiceCommand::Stop => systemctl_allow_inactive(&["stop", UNIT_NAME]),
        ServiceCommand::Restart => systemctl(&["restart", UNIT_NAME]),
        ServiceCommand::Status => {
            let output = systemctl_output(&["is-active", UNIT_NAME])?;
            let status = String::from_utf8_lossy(&output.stdout);
            print!("{}", status);
            if !output.status.success() && status.trim().is_empty() {
                println!("inactive");
            }
            Ok(())
        }
    }
}

fn user_unit_directory() -> Result<PathBuf> {
    let config = match env::var_os("XDG_CONFIG_HOME") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env::var_os("HOME").context("HOME is unavailable")?).join(".config"),
    };
    Ok(config.join("systemd/user"))
}

fn install_at(directory: &Path, executable: &Path) -> Result<PathBuf> {
    let executable = executable
        .to_str()
        .context("Fenrir executable path is not UTF-8")?;
    if executable.contains(['\n', '\r']) {
        bail!("Fenrir executable path contains a line break");
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("cannot create {}", directory.display()))?;
    let destination = directory.join(UNIT_NAME);
    if destination.symlink_metadata().is_ok() {
        validate_owned_regular_file(&destination)?;
    }
    let escaped = executable.replace('\\', "\\\\").replace('"', "\\\"");
    let rendered = UNIT_TEMPLATE.replace("@FENRIR_EXECUTABLE@", &format!("\"{escaped}\""));
    let temporary = directory.join(format!(".{UNIT_NAME}.{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .with_context(|| format!("cannot create {}", temporary.display()))?;
    if let Err(error) = file
        .write_all(rendered.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(&temporary);
        return Err(error).context("cannot write user service unit");
    }
    fs::rename(&temporary, &destination)?;
    fs::File::open(directory)?.sync_all()?;
    Ok(destination)
}

fn uninstall_at(directory: &Path) -> Result<PathBuf> {
    let destination = directory.join(UNIT_NAME);
    match destination.symlink_metadata() {
        Ok(_) => {
            validate_owned_regular_file(&destination)?;
            fs::remove_file(&destination)?;
            fs::File::open(directory)?.sync_all()?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(destination)
}

fn validate_owned_regular_file(path: &Path) -> Result<()> {
    let metadata = path.symlink_metadata()?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        bail!("refusing unsafe service unit at {}", path.display());
    }
    if metadata.uid() != unsafe { libc::geteuid() } {
        bail!("service unit is owned by another UID");
    }
    Ok(())
}

fn systemctl(arguments: &[&str]) -> Result<()> {
    let output = systemctl_output(arguments)?;
    if !output.status.success() {
        bail!(
            "systemctl --user {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn systemctl_allow_inactive(arguments: &[&str]) -> Result<()> {
    let output = systemctl_output(arguments)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.contains("not loaded") && !stderr.contains("not found") {
            bail!(
                "systemctl --user {} failed: {}",
                arguments.join(" "),
                stderr.trim()
            );
        }
    }
    Ok(())
}

fn systemctl_output(arguments: &[&str]) -> Result<std::process::Output> {
    Command::new("systemctl")
        .arg("--user")
        .arg("--no-pager")
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .context("cannot execute systemctl --user")
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink, path::Path};

    use tempfile::tempdir;

    use super::{install_at, uninstall_at, UNIT_NAME};

    #[test]
    fn install_is_private_atomic_and_does_not_enable() {
        let root = tempdir().unwrap();
        let unit = install_at(root.path(), Path::new("/opt/Fenrir QA/fenrir")).unwrap();
        let source = fs::read_to_string(&unit).unwrap();
        assert!(source.contains("ExecStart=\"/opt/Fenrir QA/fenrir\" daemon"));
        assert!(source.contains("Restart=on-failure"));
        assert!(!source.contains("systemctl enable"));
        assert_eq!(unit.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn uninstall_is_idempotent_and_refuses_symlink() {
        let root = tempdir().unwrap();
        let unit = install_at(root.path(), Path::new("/usr/bin/fenrir")).unwrap();
        uninstall_at(root.path()).unwrap();
        assert!(!unit.exists());
        uninstall_at(root.path()).unwrap();
        symlink("/tmp/not-a-unit", root.path().join(UNIT_NAME)).unwrap();
        assert!(uninstall_at(root.path()).is_err());
    }

    use std::os::unix::fs::PermissionsExt;
}

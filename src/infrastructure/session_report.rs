use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

use crate::{
    domain::{
        session::valid_session_id,
        session_report::{GameSessionReport, SESSION_REPORT_FORMAT},
    },
    infrastructure::ipc::{runtime_directory, validate_private_directory},
};

#[derive(Debug, Clone)]
pub struct SessionReportStore {
    directory: PathBuf,
    owner_uid: u32,
}

impl SessionReportStore {
    pub fn discover() -> Result<Self> {
        let owner_uid = unsafe { libc::geteuid() };
        let directory = runtime_directory()?.join("reports");
        if !directory.exists() {
            fs::DirBuilder::new().mode(0o700).create(&directory)?;
        }
        validate_private_directory(&directory, owner_uid)?;
        Ok(Self {
            directory,
            owner_uid,
        })
    }

    pub fn at(directory: PathBuf) -> Result<Self> {
        let owner_uid = unsafe { libc::geteuid() };
        if !directory.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&directory)?;
        }
        validate_private_directory(&directory, owner_uid)?;
        Ok(Self {
            directory,
            owner_uid,
        })
    }

    pub fn save(&self, report: &GameSessionReport) -> Result<PathBuf> {
        validate_report(report)?;
        let destination = self.path(&report.id)?;
        if destination.symlink_metadata().is_ok() {
            bail!("refusing to overwrite an existing session report");
        }
        let payload = serde_json::to_vec_pretty(report)?;
        let temporary = self
            .directory
            .join(format!(".{}.{}.tmp", report.id, std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        if let Err(error) = file.write_all(&payload).and_then(|()| file.sync_all()) {
            let _ = fs::remove_file(&temporary);
            return Err(error.into());
        }
        fs::rename(&temporary, &destination)?;
        fs::File::open(&self.directory)?.sync_all()?;
        Ok(destination)
    }

    pub fn load(&self, id: &str) -> Result<GameSessionReport> {
        let path = self.path(id)?;
        validate_file(&path, self.owner_uid)?;
        let report: GameSessionReport = serde_json::from_slice(&fs::read(&path)?)?;
        validate_report(&report)?;
        if report.id != id {
            bail!("session report id does not match its filename");
        }
        Ok(report)
    }

    pub fn list(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let path = entry?.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            validate_file(&path, self.owner_uid)?;
            if let Some(id) = path.file_stem().and_then(|value| value.to_str()) {
                if valid_session_id(id) {
                    ids.push(id.to_owned());
                }
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    pub fn path(&self, id: &str) -> Result<PathBuf> {
        if !valid_session_id(id) {
            bail!("invalid session report id");
        }
        Ok(self.directory.join(format!("{id}.json")))
    }
}

fn validate_report(report: &GameSessionReport) -> Result<()> {
    if report.format != SESSION_REPORT_FORMAT || !valid_session_id(&report.id) {
        bail!("invalid session report format or id");
    }
    if report.process_name.contains('/') || report.process_name.len() > 128 {
        bail!("session report process name is not sanitized");
    }
    if report
        .policy_transitions
        .iter()
        .flat_map(|transition| &transition.reasons)
        .any(|reason| reason.split_whitespace().any(|word| word.starts_with('/')))
    {
        bail!("session report contains an absolute path");
    }
    Ok(())
}

fn validate_file(path: &Path, uid: u32) -> Result<()> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| format!("cannot inspect {}", path.display()))?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        bail!("session report is not a regular file");
    }
    if metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        bail!("session report owner or permissions are unsafe");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::tempdir;

    use crate::domain::{
        session::SessionMode,
        session_report::{
            GameSessionReport, RollbackResult, RuntimeOverhead, SESSION_REPORT_FORMAT,
        },
    };

    use super::SessionReportStore;

    fn report() -> GameSessionReport {
        GameSessionReport {
            format: SESSION_REPORT_FORMAT.to_owned(),
            id: "report-qa-1".to_owned(),
            session_id: Some("session-qa-1".to_owned()),
            started_at: 10,
            ended_at: 20,
            duration_seconds: 10,
            process_name: "qa-game".to_owned(),
            profile_id: None,
            mode: SessionMode::DryRun,
            peak_game_memory_bytes: 10,
            minimum_available_memory_bytes: 20,
            peak_swap_bytes: 30,
            peak_global_psi: Some(1.0),
            peak_cgroup_psi: None,
            oom_events: 0,
            oom_kill_events: 0,
            memory_low_changes: Vec::new(),
            policy_transitions: Vec::new(),
            rollback_result: RollbackResult {
                status: "complete".to_owned(),
                errors: Vec::new(),
                memory_low_restored: true,
            },
            runtime_overhead: RuntimeOverhead {
                average_cpu_percent: 0.1,
                peak_cpu_percent: 0.2,
                peak_rss_bytes: 10,
                initial_rss_bytes: 8,
                final_rss_bytes: 9,
                initial_open_files: 4,
                final_open_files: 4,
                peak_open_files: 4,
                peak_event_queue_len: 1,
                samples: 10,
            },
        }
    }

    #[test]
    fn report_round_trip_is_private_and_no_overwrite() {
        let root = tempdir().unwrap();
        let store = SessionReportStore::at(root.path().join("reports")).unwrap();
        let path = store.save(&report()).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(store.load("report-qa-1").unwrap(), report());
        assert_eq!(store.list().unwrap(), vec!["report-qa-1"]);
        assert!(store.save(&report()).is_err());
    }

    #[test]
    fn report_rejects_personal_paths() {
        let root = tempdir().unwrap();
        let store = SessionReportStore::at(root.path().join("reports")).unwrap();
        let mut report = report();
        report.process_name = "/home/user/game".to_owned();
        assert!(store.save(&report).is_err());
    }

    #[test]
    fn sober_report_round_trip_preserves_versioned_profile() {
        let root = tempdir().unwrap();
        let store = SessionReportStore::at(root.path().join("reports")).unwrap();
        let mut report = report();
        report.id = "report-sober-1".to_owned();
        report.profile_id = Some("sober-roblox".to_owned());
        store.save(&report).unwrap();
        assert_eq!(
            store.load("report-sober-1").unwrap().profile_id.as_deref(),
            Some("sober-roblox")
        );
    }
}

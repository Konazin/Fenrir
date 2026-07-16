use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

use crate::{
    config::CgroupConfig,
    domain::{
        cgroup::CgroupCapabilities,
        session::{
            classify_rollback_membership, unix_seconds, AppliedActionRecord, GameSession,
            OriginalValue, PlannedAction, RollbackMembership, RollbackStatus, SessionLifecycle,
            SessionMode,
        },
    },
    infrastructure::{
        cgroup::read_cgroup_members_recursive,
        procfs::{ProcessCollector, ProcessDetails, ProcessError},
        session_journal::JournalPersistence,
    },
};

pub struct CgroupExecutor<'a> {
    capabilities: &'a CgroupCapabilities,
    config: &'a CgroupConfig,
    collector: &'a ProcessCollector,
    journal: Option<&'a dyn JournalPersistence>,
    cleanup_retries: usize,
    cleanup_retry_delay_ms: u64,
}

impl<'a> CgroupExecutor<'a> {
    pub fn new(
        capabilities: &'a CgroupCapabilities,
        config: &'a CgroupConfig,
        collector: &'a ProcessCollector,
    ) -> Self {
        Self {
            capabilities,
            config,
            collector,
            journal: None,
            cleanup_retries: 1,
            cleanup_retry_delay_ms: 0,
        }
    }

    pub fn with_journal(
        capabilities: &'a CgroupCapabilities,
        config: &'a CgroupConfig,
        collector: &'a ProcessCollector,
        journal: &'a dyn JournalPersistence,
    ) -> Self {
        Self {
            capabilities,
            config,
            collector,
            journal: Some(journal),
            cleanup_retries: 1,
            cleanup_retry_delay_ms: 0,
        }
    }

    pub fn with_cleanup_retries(mut self, count: usize, delay_ms: u64) -> Self {
        self.cleanup_retries = count.max(1);
        self.cleanup_retry_delay_ms = delay_ms;
        self
    }

    pub fn create(&self, session: &mut GameSession) -> Result<()> {
        self.require_active(session)?;
        let base = self.validated_base_and_target(session)?;
        if self.config.controllers.memory
            && !self.capabilities.memory_controller_enabled
            && self.config.experimental.allow_subtree_control_write
        {
            self.enable_memory_controller(session, &base)?;
        }

        match session.cgroup_path.symlink_metadata() {
            Ok(metadata) => {
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    bail!("session cgroup exists but is not a safe directory");
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.persist(session)?;
                fs::create_dir(&session.cgroup_path).with_context(|| {
                    format!(
                        "failed to create session cgroup {}",
                        session.cgroup_path.display()
                    )
                })?;
                session.applied_actions.push(AppliedActionRecord {
                    action: PlannedAction::CreateDirectory {
                        path: session.cgroup_path.clone(),
                    },
                    applied_unix_seconds: unix_seconds(),
                });
                self.persist(session)?;
            }
            Err(error) => return Err(error).context("failed to inspect session cgroup"),
        }
        let canonical = session
            .cgroup_path
            .canonicalize()
            .context("failed to canonicalize created session cgroup")?;
        if canonical.parent() != Some(base.as_path()) {
            bail!("created session cgroup escaped its delegated base");
        }
        Ok(())
    }

    pub fn attach(&self, session: &mut GameSession) -> Result<()> {
        self.require_active(session)?;
        if !self.config.experimental.allow_process_move {
            bail!("active process movement is disabled by cgroup.experimental.allow_process_move");
        }
        self.validated_base_and_target(session)?;
        validate_control_file(&session.cgroup_path.join("cgroup.procs"))?;

        let mut errors = Vec::new();
        for index in 0..session.known_processes.len() {
            if !session.known_processes[index].approved_for_move
                || session.known_processes[index].moved
            {
                continue;
            }
            if let Err(error) = self.attach_one(session, index) {
                errors.push(error.to_string());
            }
            self.persist(session)?;
        }
        if errors.is_empty() {
            if session.lifecycle == SessionLifecycle::Prepared {
                session.transition(SessionLifecycle::Attached)?;
            } else if !matches!(
                session.lifecycle,
                SessionLifecycle::Attached | SessionLifecycle::Running
            ) {
                bail!("session lifecycle does not accept additional attaches");
            }
            self.persist(session)?;
            Ok(())
        } else {
            let _ = session.transition(SessionLifecycle::Failed);
            bail!(
                "one or more processes could not be attached: {}",
                errors.join("; ")
            )
        }
    }

    pub fn rollback(&self, session: &mut GameSession) -> Result<RollbackStatus> {
        if session.rollback_already_attempted() {
            return Ok(session.rollback_status);
        }
        if session.mode != SessionMode::Active {
            session.rollback_status = RollbackStatus::Unnecessary;
            session.rollback_unix_seconds = Some(unix_seconds());
            if session.lifecycle != SessionLifecycle::Stopping {
                session.transition(SessionLifecycle::Stopping)?;
            }
            session.transition(SessionLifecycle::RolledBack)?;
            self.persist(session)?;
            return Ok(session.rollback_status);
        }
        let rollback_base = self.validated_base_and_target(session)?;
        if session.lifecycle != SessionLifecycle::Stopping {
            session.transition(SessionLifecycle::Stopping)?;
        }
        let initially_moved = session
            .known_processes
            .iter()
            .filter(|process| process.moved)
            .count();

        for index in (0..session.known_processes.len()).rev() {
            if !session.known_processes[index].moved {
                continue;
            }
            if let Err(error) = self.rollback_process(session, index) {
                session.rollback_errors.push(error.to_string());
            }
            self.persist(session)?;
        }

        if self.config.cleanup_on_exit {
            let mut last_error = None;
            for attempt in 0..self.cleanup_retries {
                match self.remove_empty_cgroup(session) {
                    Ok(()) => {
                        last_error = None;
                        break;
                    }
                    Err(error) => {
                        last_error = Some(error);
                        if attempt + 1 < self.cleanup_retries {
                            std::thread::sleep(std::time::Duration::from_millis(
                                self.cleanup_retry_delay_ms,
                            ));
                        }
                    }
                }
            }
            if let Some(error) = last_error {
                session.rollback_errors.push(error.to_string());
            }
        }
        if let Err(error) = self.restore_controllers(session, &rollback_base) {
            session.rollback_errors.push(error.to_string());
        }

        let still_moved = session
            .known_processes
            .iter()
            .filter(|process| process.moved)
            .count();
        if session.rollback_errors.is_empty() {
            session.rollback_status = RollbackStatus::Complete;
            session.rollback_unix_seconds = Some(unix_seconds());
            session.transition(SessionLifecycle::RolledBack)?;
        } else {
            session.rollback_status = if initially_moved > 0 && still_moved == initially_moved {
                RollbackStatus::Impossible
            } else {
                RollbackStatus::Partial
            };
            session.rollback_unix_seconds = Some(unix_seconds());
            session.transition(SessionLifecycle::Failed)?;
        }
        self.persist(session)?;
        Ok(session.rollback_status)
    }

    fn attach_one(&self, session: &mut GameSession, index: usize) -> Result<()> {
        let expected = session.known_processes[index].clone();
        let current = match self.collector.details(expected.pid) {
            Ok(current) => current,
            Err(ProcessError::Exited(_)) => {
                session.known_processes[index].approved_for_move = false;
                return Ok(());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to revalidate PID {}", expected.pid))
            }
        };
        validate_process(
            &current,
            expected.start_time_ticks,
            expected.uid,
            self.config,
        )?;
        let current_cgroup = self.absolute_membership(&current.cgroup)?;
        if current_cgroup == session.cgroup_path {
            session.known_processes[index].moved = true;
            session.known_processes[index].moved_unix_seconds = Some(unix_seconds());
            return Ok(());
        }
        if current_cgroup != expected.original_cgroup {
            bail!(
                "PID {} moved from its recorded source before attach",
                expected.pid
            );
        }

        self.validate_cgroup_directory(&session.cgroup_path)?;
        self.persist(session)?;
        write_pid(&session.cgroup_path.join("cgroup.procs"), expected.pid)?;
        let confirmed = match self.collector.details(expected.pid) {
            Ok(confirmed) => confirmed,
            Err(ProcessError::Exited(_)) => {
                session.known_processes[index].moved = false;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        validate_process(
            &confirmed,
            expected.start_time_ticks,
            expected.uid,
            self.config,
        )?;
        if self.absolute_membership(&confirmed.cgroup)? != session.cgroup_path {
            bail!(
                "PID {} did not appear in the destination cgroup",
                expected.pid
            );
        }
        session.known_processes[index].moved = true;
        session.known_processes[index].moved_unix_seconds = Some(unix_seconds());
        session.applied_actions.push(AppliedActionRecord {
            action: PlannedAction::MoveProcess {
                pid: expected.pid,
                from: expected.original_cgroup.clone(),
                to: session.cgroup_path.clone(),
            },
            applied_unix_seconds: unix_seconds(),
        });
        Ok(())
    }

    fn rollback_process(&self, session: &mut GameSession, index: usize) -> Result<()> {
        let expected = session.known_processes[index].clone();
        let current = match self.collector.details(expected.pid) {
            Ok(current) => current,
            Err(ProcessError::Exited(_)) => {
                session.known_processes[index].moved = false;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        validate_process(
            &current,
            expected.start_time_ticks,
            expected.uid,
            self.config,
        )?;
        let current_cgroup = self.absolute_membership(&current.cgroup)?;
        match classify_rollback_membership(
            &current_cgroup,
            &expected.original_cgroup,
            &session.cgroup_path,
        ) {
            RollbackMembership::AlreadyOriginal => {
                session.known_processes[index].moved = false;
                return Ok(());
            }
            RollbackMembership::InSessionRoot | RollbackMembership::InSessionSubgroup => {}
            RollbackMembership::MovedExternally(path) => {
                bail!(
                    "PID {} was moved externally to {}; refusing rollback move",
                    expected.pid,
                    path.display()
                );
            }
        }
        self.validate_cgroup_directory(&expected.original_cgroup)?;
        self.persist(session)?;
        write_pid(&expected.original_cgroup.join("cgroup.procs"), expected.pid)?;
        let confirmed = match self.collector.details(expected.pid) {
            Ok(confirmed) => confirmed,
            Err(ProcessError::Exited(_)) => {
                session.known_processes[index].moved = false;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        validate_process(
            &confirmed,
            expected.start_time_ticks,
            expected.uid,
            self.config,
        )?;
        if self.absolute_membership(&confirmed.cgroup)? != expected.original_cgroup {
            bail!(
                "PID {} rollback membership could not be confirmed",
                expected.pid
            );
        }
        session.known_processes[index].moved = false;
        Ok(())
    }

    fn remove_empty_cgroup(&self, session: &mut GameSession) -> Result<()> {
        match session.cgroup_path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("failed to inspect session cgroup"),
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                bail!("refusing to remove an unsafe session cgroup path")
            }
            Ok(_) => {}
        }
        let members = read_cgroup_members_recursive(&session.cgroup_path)
            .context("failed to inspect recursive session membership")?;
        if !members.is_empty() {
            bail!(
                "session cgroup still contains unjournaled or unrestored PIDs: {:?}",
                members
            );
        }
        self.persist(session)?;
        fs::remove_dir(&session.cgroup_path).context("failed to remove empty session cgroup")?;
        session.applied_actions.push(AppliedActionRecord {
            action: PlannedAction::RemoveDirectory {
                path: session.cgroup_path.clone(),
            },
            applied_unix_seconds: unix_seconds(),
        });
        self.persist(session)?;
        Ok(())
    }

    fn enable_memory_controller(&self, session: &mut GameSession, base: &Path) -> Result<()> {
        let path = base.join("cgroup.subtree_control");
        validate_control_file(&path)?;
        let original = fs::read_to_string(&path)
            .with_context(|| format!("failed to snapshot {}", path.display()))?;
        session.original_values.push(OriginalValue {
            path: path.clone(),
            value: original,
        });
        self.persist(session)?;
        write_value(&path, "+memory")?;
        let enabled = fs::read_to_string(&path)
            .with_context(|| format!("failed to verify {}", path.display()))?;
        if !enabled.split_whitespace().any(|value| value == "memory") {
            bail!("memory controller was not enabled after the write");
        }
        session.applied_actions.push(AppliedActionRecord {
            action: PlannedAction::EnableController {
                controller: "memory".to_owned(),
            },
            applied_unix_seconds: unix_seconds(),
        });
        self.persist(session)?;
        Ok(())
    }

    fn restore_controllers(&self, session: &GameSession, base: &Path) -> Result<()> {
        for original in &session.original_values {
            if original.path != base.join("cgroup.subtree_control") {
                bail!("journal contains an unexpected controller rollback path");
            }
            let had_memory = original
                .value
                .split_whitespace()
                .any(|controller| controller == "memory");
            if !had_memory {
                self.persist(session)?;
                write_value(&original.path, "-memory")?;
            }
        }
        Ok(())
    }

    fn require_active(&self, session: &GameSession) -> Result<()> {
        if session.mode != SessionMode::Active || !self.config.enabled {
            bail!("cgroup writes require an active session and cgroup.enabled = true");
        }
        if !self.capabilities.can_create_subgroup {
            bail!("capability discovery did not authorize subgroup creation");
        }
        Ok(())
    }

    fn validated_base_and_target(&self, session: &GameSession) -> Result<PathBuf> {
        let configured_base = self
            .capabilities
            .writable_base
            .as_deref()
            .context("no writable cgroup base was discovered")?;
        let base = configured_base
            .canonicalize()
            .context("failed to canonicalize writable cgroup base")?;
        let parent = session
            .cgroup_path
            .parent()
            .context("session cgroup has no parent")?
            .canonicalize()
            .context("failed to canonicalize session cgroup parent")?;
        if parent != base
            || session
                .cgroup_path
                .file_name()
                .and_then(|name| name.to_str())
                != Some(session.id.as_str())
        {
            bail!("session cgroup is outside the delegated base");
        }
        Ok(base)
    }

    fn absolute_membership(&self, membership: &Path) -> Result<PathBuf> {
        let root = self
            .capabilities
            .mount_root
            .as_deref()
            .context("cgroup mount root is unavailable")?;
        let mount = self
            .capabilities
            .mount_point
            .as_deref()
            .context("cgroup mount point is unavailable")?;
        let suffix = membership
            .strip_prefix(root)
            .context("process membership is outside the cgroup mount root")?;
        Ok(mount.join(suffix))
    }

    fn validate_cgroup_directory(&self, path: &Path) -> Result<()> {
        let mount = self
            .capabilities
            .mount_point
            .as_deref()
            .context("cgroup mount point is unavailable")?
            .canonicalize()
            .context("failed to canonicalize cgroup mount point")?;
        let path = path
            .canonicalize()
            .with_context(|| format!("failed to canonicalize cgroup path {}", path.display()))?;
        if !path.starts_with(mount) {
            bail!("cgroup path is outside the discovered cgroup2 mount");
        }
        Ok(())
    }

    fn persist(&self, session: &GameSession) -> Result<()> {
        if let Some(journal) = self.journal {
            journal
                .persist(session)
                .context("failed to persist the session journal after an action")?;
        }
        Ok(())
    }
}

fn validate_process(
    process: &ProcessDetails,
    expected_start: u64,
    expected_uid: u32,
    config: &CgroupConfig,
) -> Result<()> {
    if process.identity.pid <= 1 {
        bail!("refusing to move PID 0 or PID 1");
    }
    if process.identity.start_time_ticks != expected_start {
        bail!("PID {} was reused", process.identity.pid);
    }
    if process.uid != expected_uid {
        bail!("PID {} belongs to a different UID", process.identity.pid);
    }
    if process.kernel_thread {
        bail!("PID {} is a kernel thread", process.identity.pid);
    }
    if config
        .protected_process_names
        .iter()
        .any(|name| name == &process.command)
    {
        bail!("PID {} is explicitly protected", process.identity.pid);
    }
    Ok(())
}

fn validate_control_file(path: &Path) -> Result<()> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("refusing unsafe cgroup control file {}", path.display());
    }
    Ok(())
}

fn write_pid(path: &Path, pid: u32) -> Result<()> {
    write_value(path, &pid.to_string())
}

fn write_value(path: &Path, value: &str) -> Result<()> {
    validate_control_file(path)?;
    let mut file = loop {
        match fs::OpenOptions::new().write(true).open(path) {
            Ok(file) => break file,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(classify_cgroup_io("open", path, error)),
        }
    };
    loop {
        match file.write_all(value.as_bytes()) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(classify_cgroup_io("write", path, error)),
        }
    }
}

fn classify_cgroup_io(operation: &str, path: &Path, error: io::Error) -> anyhow::Error {
    let classification = match error.raw_os_error() {
        Some(libc::ESRCH) => "process exited (ESRCH)",
        Some(libc::ENOENT) => "control path disappeared (ENOENT)",
        Some(libc::EBUSY) => "cgroup is busy (EBUSY)",
        Some(libc::EPERM) => "operation not permitted (EPERM)",
        Some(libc::EACCES) => "access denied (EACCES)",
        Some(libc::EINTR) => "operation interrupted (EINTR)",
        _ => "unclassified cgroup I/O failure",
    };
    anyhow::anyhow!(
        "failed to {operation} {}: {classification}: {error}",
        path.display()
    )
}

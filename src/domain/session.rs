use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionMode {
    ObserveOnly,
    DryRun,
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionLifecycle {
    Created,
    Prepared,
    Attached,
    Running,
    Stopping,
    RolledBack,
    Failed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RollbackStatus {
    #[default]
    NotStarted,
    Complete,
    Partial,
    Impossible,
    Unnecessary,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryLowRestoreStatus {
    #[default]
    NotRequired,
    Pending,
    Complete,
    Partial,
    RefusedExternalChange,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryProtectionRecord {
    pub original_low_bytes: Option<u64>,
    pub pending_target_bytes: Option<u64>,
    pub applied_low_bytes: Option<u64>,
    pub last_adjustment_unix_seconds: Option<u64>,
    pub restore_status: MemoryLowRestoreStatus,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackMembership {
    InSessionRoot,
    InSessionSubgroup,
    AlreadyOriginal,
    MovedExternally(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum PlannedAction {
    CreateDirectory {
        path: PathBuf,
    },
    EnableController {
        controller: String,
    },
    MoveProcess {
        pid: u32,
        from: PathBuf,
        to: PathBuf,
    },
    WriteValue {
        path: PathBuf,
        value: String,
    },
    RemoveDirectory {
        path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionProcess {
    pub pid: u32,
    pub start_time_ticks: u64,
    pub uid: u32,
    pub command: String,
    pub original_cgroup: PathBuf,
    pub approved_for_move: bool,
    pub moved: bool,
    pub moved_unix_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalValue {
    pub path: PathBuf,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedActionRecord {
    pub action: PlannedAction,
    pub applied_unix_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameSession {
    pub id: String,
    pub initial_pid: u32,
    pub initial_start_time_ticks: u64,
    pub owner_uid: u32,
    pub cgroup_path: PathBuf,
    pub mode: SessionMode,
    pub lifecycle: SessionLifecycle,
    pub created_unix_seconds: u64,
    pub updated_unix_seconds: u64,
    pub rollback_unix_seconds: Option<u64>,
    pub known_processes: Vec<SessionProcess>,
    pub original_values: Vec<OriginalValue>,
    pub applied_actions: Vec<AppliedActionRecord>,
    pub rollback_errors: Vec<String>,
    pub rollback_status: RollbackStatus,
    #[serde(default)]
    pub memory_protection: MemoryProtectionRecord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPlan {
    pub session: GameSession,
    pub identity_validated: bool,
    pub files_to_read: Vec<PathBuf>,
    pub actions: Vec<PlannedAction>,
    pub rollback_actions: Vec<PlannedAction>,
    pub risks: Vec<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SessionError {
    #[error("invalid session id")]
    InvalidId,
    #[error("PID 0 and PID 1 cannot be game-session roots")]
    InvalidRootPid,
    #[error("session cgroup path must be absolute and have a safe final component")]
    InvalidCgroupPath,
    #[error("invalid lifecycle transition from {from:?} to {to:?}")]
    InvalidTransition {
        from: SessionLifecycle,
        to: SessionLifecycle,
    },
    #[error("a game session must contain its initial process")]
    MissingInitialProcess,
}

impl GameSession {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        initial_pid: u32,
        initial_start_time_ticks: u64,
        owner_uid: u32,
        cgroup_path: PathBuf,
        mode: SessionMode,
        created_unix_seconds: u64,
        known_processes: Vec<SessionProcess>,
    ) -> Result<Self, SessionError> {
        if !valid_session_id(&id) {
            return Err(SessionError::InvalidId);
        }
        if initial_pid <= 1 {
            return Err(SessionError::InvalidRootPid);
        }
        if !cgroup_path.is_absolute()
            || cgroup_path
                .file_name()
                .and_then(|name| name.to_str())
                .is_none_or(|name| !valid_session_id(name))
        {
            return Err(SessionError::InvalidCgroupPath);
        }
        if !known_processes.iter().any(|process| {
            process.pid == initial_pid && process.start_time_ticks == initial_start_time_ticks
        }) {
            return Err(SessionError::MissingInitialProcess);
        }

        Ok(Self {
            id,
            initial_pid,
            initial_start_time_ticks,
            owner_uid,
            cgroup_path,
            mode,
            lifecycle: SessionLifecycle::Created,
            created_unix_seconds,
            updated_unix_seconds: created_unix_seconds,
            rollback_unix_seconds: None,
            known_processes,
            original_values: Vec::new(),
            applied_actions: Vec::new(),
            rollback_errors: Vec::new(),
            rollback_status: RollbackStatus::NotStarted,
            memory_protection: MemoryProtectionRecord::default(),
        })
    }

    pub fn transition(&mut self, to: SessionLifecycle) -> Result<(), SessionError> {
        let valid = matches!(
            (self.lifecycle, to),
            (SessionLifecycle::Created, SessionLifecycle::Prepared)
                | (SessionLifecycle::Created, SessionLifecycle::Stopping)
                | (SessionLifecycle::Created, SessionLifecycle::Failed)
                | (SessionLifecycle::Prepared, SessionLifecycle::Attached)
                | (SessionLifecycle::Prepared, SessionLifecycle::Running)
                | (SessionLifecycle::Prepared, SessionLifecycle::Stopping)
                | (SessionLifecycle::Prepared, SessionLifecycle::Failed)
                | (SessionLifecycle::Attached, SessionLifecycle::Running)
                | (SessionLifecycle::Attached, SessionLifecycle::Stopping)
                | (SessionLifecycle::Attached, SessionLifecycle::Failed)
                | (SessionLifecycle::Running, SessionLifecycle::Stopping)
                | (SessionLifecycle::Running, SessionLifecycle::Failed)
                | (SessionLifecycle::Failed, SessionLifecycle::Stopping)
                | (SessionLifecycle::Stopping, SessionLifecycle::RolledBack)
                | (SessionLifecycle::Stopping, SessionLifecycle::Failed)
        );
        if !valid {
            return Err(SessionError::InvalidTransition {
                from: self.lifecycle,
                to,
            });
        }
        self.lifecycle = to;
        self.updated_unix_seconds = unix_seconds();
        Ok(())
    }

    pub fn rollback_already_attempted(&self) -> bool {
        self.rollback_status != RollbackStatus::NotStarted
            || self.lifecycle == SessionLifecycle::RolledBack
    }
}

pub fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

pub fn classify_rollback_membership(
    current: &std::path::Path,
    original: &std::path::Path,
    session: &std::path::Path,
) -> RollbackMembership {
    if current == original {
        RollbackMembership::AlreadyOriginal
    } else if current == session {
        RollbackMembership::InSessionRoot
    } else if current.starts_with(session) {
        RollbackMembership::InSessionSubgroup
    } else {
        RollbackMembership::MovedExternally(current.to_path_buf())
    }
}

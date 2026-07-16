use std::{collections::BTreeSet, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::metrics::MemoryPressure;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CgroupCapabilities {
    pub v2_available: bool,
    pub mount_root: Option<PathBuf>,
    pub mount_point: Option<PathBuf>,
    pub current_cgroup: Option<PathBuf>,
    pub writable_base: Option<PathBuf>,
    pub writable_directories: Vec<PathBuf>,
    pub available_controllers: BTreeSet<String>,
    pub enabled_controllers: BTreeSet<String>,
    pub can_create_subgroup: bool,
    pub can_move_processes: bool,
    pub memory_controller_available: bool,
    pub memory_controller_enabled: bool,
    pub memory_metrics_available: bool,
    pub memory_events_available: bool,
    pub memory_local_events_available: bool,
    pub memory_pressure_available: bool,
    pub current_process_count: Option<usize>,
    pub populated: Option<bool>,
    pub frozen: Option<bool>,
    pub systemd_user_session: bool,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CgroupMemoryStat {
    pub anon: Option<u64>,
    pub file: Option<u64>,
    pub kernel: Option<u64>,
    pub kernel_stack: Option<u64>,
    pub pagetables: Option<u64>,
    pub sock: Option<u64>,
    pub shmem: Option<u64>,
    pub file_mapped: Option<u64>,
    pub file_dirty: Option<u64>,
    pub inactive_anon: Option<u64>,
    pub active_anon: Option<u64>,
    pub inactive_file: Option<u64>,
    pub active_file: Option<u64>,
    pub workingset_refault: Option<u64>,
    pub pgfault: Option<u64>,
    pub pgmajfault: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CgroupMemoryEvents {
    pub low: u64,
    pub high: u64,
    pub max: u64,
    pub oom: u64,
    pub oom_kill: u64,
    pub oom_group_kill: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CgroupEvents {
    pub populated: bool,
    pub frozen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryControllerState {
    Unavailable,
    AvailableInAncestor(PathBuf),
    NotEnabled(PathBuf),
    EnabledNotDelegated(PathBuf),
    SessionFilesMissing { path: PathBuf, missing: Vec<String> },
    IncorrectPath(PathBuf),
    RestrictedMountOrNamespace,
    PermissionDenied(PathBuf),
    Ready(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryControllerDiagnostic {
    pub state: MemoryControllerState,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CgroupMemoryMetrics {
    pub current_bytes: u64,
    pub peak_bytes: Option<u64>,
    pub low_bytes: Option<u64>,
    pub high_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
    pub oom_events: u64,
    pub oom_kill_events: u64,
    pub high_events: u64,
    pub max_events: u64,
    pub events_local: Option<CgroupMemoryEvents>,
    pub stat: CgroupMemoryStat,
    pub pressure: Option<MemoryPressure>,
}

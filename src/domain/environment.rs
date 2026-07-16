use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CgroupVersion {
    V2,
    LegacyOrMixed,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapabilityState {
    Available,
    Degraded,
    Unavailable,
    PermissionDenied,
    Restricted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompatibilityMode {
    Full,
    ObserveOnly,
    DryRunOnly,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentProfile {
    pub kernel_release: String,
    pub distribution: Option<String>,
    pub systemd_version: Option<String>,
    pub cgroup_version: CgroupVersion,
    pub cgroup_namespace: bool,
    pub container_runtime: Option<String>,
    pub lsm: Vec<String>,
    pub memory_controller: CapabilityState,
    pub psi_global: CapabilityState,
    pub psi_cgroup: CapabilityState,
    pub delegation: CapabilityState,
    pub active_mode_supported: bool,
    pub compatibility: CompatibilityMode,
    pub reasons: Vec<String>,
}

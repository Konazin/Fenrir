use serde::{Deserialize, Serialize};

use crate::domain::session::SessionMode;

pub const SESSION_REPORT_FORMAT: &str = "FENRIR_SESSION_REPORT_V1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameSessionReport {
    pub format: String,
    pub id: String,
    pub session_id: Option<String>,
    pub started_at: u64,
    pub ended_at: u64,
    pub duration_seconds: u64,
    pub process_name: String,
    pub profile_id: Option<String>,
    pub mode: SessionMode,
    pub peak_game_memory_bytes: u64,
    pub minimum_available_memory_bytes: u64,
    pub peak_swap_bytes: u64,
    pub peak_global_psi: Option<f64>,
    pub peak_cgroup_psi: Option<f64>,
    pub oom_events: u64,
    pub oom_kill_events: u64,
    pub memory_low_changes: Vec<MemoryLowChange>,
    pub policy_transitions: Vec<PolicyTransition>,
    pub rollback_result: RollbackResult,
    pub runtime_overhead: RuntimeOverhead,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryLowChange {
    pub unix_seconds: u64,
    pub previous_bytes: u64,
    pub target_bytes: u64,
    pub verified_bytes: u64,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyTransition {
    pub unix_seconds: u64,
    pub from: String,
    pub to: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RollbackResult {
    pub status: String,
    pub errors: Vec<String>,
    pub memory_low_restored: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeOverhead {
    pub average_cpu_percent: f64,
    pub peak_cpu_percent: f64,
    pub peak_rss_bytes: u64,
    pub initial_rss_bytes: u64,
    pub final_rss_bytes: u64,
    pub initial_open_files: usize,
    pub final_open_files: usize,
    pub peak_open_files: usize,
    pub peak_event_queue_len: usize,
    pub samples: u64,
}

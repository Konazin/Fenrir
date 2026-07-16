use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{
    environment::EnvironmentProfile,
    profile::{DetectedProfile, MachineRecommendation},
    session::GameSession,
};

pub const IPC_VERSION: &str = "FENRIR_IPC_V1";
pub const MAX_IPC_PAYLOAD_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestEnvelope {
    pub version: String,
    pub id: u64,
    pub request: IpcRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "PascalCase", deny_unknown_fields)]
pub enum IpcRequest {
    GetStatus {},
    GetSnapshot {},
    ListProcesses {},
    InspectProcess {
        pid: u32,
    },
    ListSessions {},
    InspectSession {
        session_id: String,
    },
    StartObserve {
        pid: u32,
    },
    StartDryRun {
        pid: u32,
    },
    StartSession {
        pid: u32,
        preset: SessionPreset,
        confirmation: Option<String>,
    },
    StopRuntime {},
    GetMemoryPlan {
        session_id: String,
    },
    ApplyMemoryLow {
        session_id: String,
    },
    RestoreMemoryLow {
        session_id: String,
    },
    RunDoctor {},
    ExportDiagnostic {},
    ListSessionReports {},
    InspectSessionReport {
        report_id: String,
    },
    ExportSessionReport {
        report_id: String,
    },
}

impl IpcRequest {
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::StartObserve { .. }
                | Self::StartDryRun { .. }
                | Self::StartSession { .. }
                | Self::StopRuntime {}
                | Self::ApplyMemoryLow { .. }
                | Self::RestoreMemoryLow { .. }
                | Self::ExportDiagnostic {}
                | Self::ExportSessionReport { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum SessionPreset {
    Safe,
    Balanced,
    Experimental,
}

impl SessionPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Safe => "Safe",
            Self::Balanced => "Balanced",
            Self::Experimental => "Experimental",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseEnvelope {
    pub version: String,
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<IpcError>,
}

impl ResponseEnvelope {
    pub fn success<T: Serialize>(id: u64, data: T) -> Self {
        match serde_json::to_value(data) {
            Ok(data) => Self {
                version: IPC_VERSION.to_owned(),
                id,
                ok: true,
                data: Some(data),
                error: None,
            },
            Err(error) => Self::failure(id, "serialization", error.to_string(), false),
        }
    }

    pub fn failure(
        id: u64,
        code: impl Into<String>,
        message: impl Into<String>,
        retriable: bool,
    ) -> Self {
        Self {
            version: IPC_VERSION.to_owned(),
            id,
            ok: false,
            data: None,
            error: Some(IpcError {
                code: code.into(),
                message: message.into(),
                retriable,
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpcError {
    pub code: String,
    pub message: String,
    pub retriable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusDto {
    pub daemon_pid: u32,
    pub socket: String,
    pub runtime: RuntimeStatusDto,
    pub active_opt_ins: ActiveOptInsDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeStatusDto {
    pub running: bool,
    pub pid: Option<u32>,
    pub mode: Option<String>,
    pub preset: Option<String>,
    pub session_id: Option<String>,
    pub started_unix_seconds: Option<u64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveOptInsDto {
    pub cgroup_enabled: bool,
    pub cgroup_mode_active: bool,
    pub runtime_active_enabled: bool,
    pub allow_active_run: bool,
    pub allow_process_move: bool,
    pub memory_low_enabled: bool,
    pub memory_low_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDto {
    pub captured_unix_millis: u128,
    pub memory_total_bytes: u64,
    pub memory_available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub psi_some_avg10: Option<f64>,
    pub psi_full_avg10: Option<f64>,
    pub runtime: RuntimeStatusDto,
    pub active_opt_ins: ActiveOptInsDto,
    pub policy_state: Option<String>,
    pub policy_reasons: Vec<String>,
    pub process: Option<ProcessSnapshotDto>,
    pub cgroup_psi_some_avg10: Option<f64>,
    pub cgroup_psi_full_avg10: Option<f64>,
    pub memory_current_bytes: Option<u64>,
    pub memory_low_original_bytes: Option<u64>,
    pub memory_low_current_bytes: Option<u64>,
    pub memory_low_suggested_bytes: Option<u64>,
    pub memory_outside_cgroup_bytes: Option<u64>,
    pub session_process_count: usize,
    pub oom_events: u64,
    pub oom_kill_events: u64,
    pub major_faults: Option<u64>,
    pub fenrir_cpu_percent: f64,
    pub fenrir_rss_bytes: u64,
    pub fenrir_open_files: usize,
    pub event_queue_len: usize,
    pub telemetry_healthy: bool,
    pub events: Vec<EventDto>,
    pub machine_recommendation: MachineRecommendation,
    pub snapshot_scan_duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessSnapshotDto {
    pub pid: u32,
    pub name: String,
    pub rss_bytes: u64,
    pub tree_rss_bytes: u64,
    pub tree_process_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessDto {
    pub pid: u32,
    pub name: String,
    pub command: String,
    pub rss_bytes: u64,
    pub cgroup: String,
    pub eligible: bool,
    pub refusal_reason: Option<String>,
    pub probable_game: bool,
    pub compatibility_layer: Option<String>,
    pub detected_profile: Option<DetectedProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventDto {
    pub unix_millis: u128,
    pub level: String,
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionListItemDto {
    pub id: String,
    pub initial_pid: Option<u32>,
    pub mode: Option<String>,
    pub lifecycle: Option<String>,
    pub updated_unix_seconds: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDto {
    pub session: GameSession,
    pub memory_low_current_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryPlanDto {
    pub session_id: String,
    pub current_low_bytes: u64,
    pub original_low_bytes: u64,
    pub suggested_low_bytes: u64,
    pub maximum_allowed_bytes: u64,
    pub game_current_bytes: u64,
    pub system_reserve_bytes: u64,
    pub desktop_reserve_bytes: u64,
    pub safety_margin_bytes: u64,
    pub applicable: bool,
    pub reason: String,
    pub warnings: Vec<String>,
    pub recommendation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorDto {
    pub profile: EnvironmentProfile,
    pub checks: Vec<DoctorCheckDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheckDto {
    pub name: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticExportDto {
    pub path: String,
    pub bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::{IpcRequest, RequestEnvelope, IPC_VERSION};

    #[test]
    fn protocol_rejects_unknown_request_and_fields() {
        let unknown =
            r#"{"version":"FENRIR_IPC_V1","id":1,"request":{"type":"RunShell","command":"id"}}"#;
        assert!(serde_json::from_str::<RequestEnvelope>(unknown).is_err());
        let extra =
            r#"{"version":"FENRIR_IPC_V1","id":1,"request":{"type":"GetStatus","path":"/tmp/x"}}"#;
        assert!(serde_json::from_str::<RequestEnvelope>(extra).is_err());
    }

    #[test]
    fn mutating_requests_are_classified_for_stricter_limits() {
        let request = RequestEnvelope {
            version: IPC_VERSION.to_owned(),
            id: 1,
            request: IpcRequest::StartDryRun { pid: 42 },
        };
        assert!(request.request.is_mutating());
        assert!(!IpcRequest::GetSnapshot {}.is_mutating());
    }
}

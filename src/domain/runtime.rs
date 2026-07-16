use crate::domain::{
    cgroup::CgroupMemoryMetrics, metrics::SystemMetrics, process::ProcessIdentity,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeState {
    Initializing,
    Attaching,
    Running,
    Finalizing,
    Finalized,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShutdownReason {
    GameExited,
    CgroupEmpty,
    SigInt,
    SigTerm,
    MonitorFailure(String),
    AttachFailure(String),
    RuntimeCancelled,
    InternalTaskFailure(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeEvent {
    MetricsUpdated,
    MembershipChanged,
    ProcessExited(ProcessIdentity),
    RescanRequired,
    ShutdownRequested(ShutdownReason),
}

#[derive(Debug, Clone, PartialEq)]
pub enum MutationCommand {
    AttachProcesses(Vec<ProcessIdentity>),
    PersistCheckpoint,
    BeginRollback(ShutdownReason),
    RemoveSessionCgroup,
    MarkRunning,
    ApplyMemoryProtection(crate::domain::memory_protection::MemoryProtectionInputs),
    RestoreMemoryProtection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MembershipSource {
    ProcessTree,
    Cgroup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MembershipSnapshot {
    pub source: MembershipSource,
    pub processes: Vec<ProcessIdentity>,
    pub truncated: bool,
}

impl Default for MembershipSnapshot {
    fn default() -> Self {
        Self {
            source: MembershipSource::ProcessTree,
            processes: Vec::new(),
            truncated: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryEventDeltas {
    pub low: u64,
    pub high: u64,
    pub max: u64,
    pub oom: u64,
    pub oom_kill: u64,
    pub oom_group_kill: u64,
    pub counter_reset: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeBacklogMetrics {
    pub pending_events: usize,
    pub pending_mutations: usize,
    pub coalesced_events: u64,
    pub rescan_required: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectionHealth {
    pub healthy: bool,
    pub consecutive_failures: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeMetricsSnapshot {
    pub system: SystemMetrics,
    pub cgroup: Option<CgroupMemoryMetrics>,
    pub membership: MembershipSnapshot,
    pub event_deltas: MemoryEventDeltas,
    pub backlog: RuntimeBacklogMetrics,
    pub runtime_health: RuntimeHealthMetrics,
    pub collection_health: CollectionHealth,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeHealthMetrics {
    pub event_queue_len: usize,
    pub mutation_queue_len: usize,
    pub dropped_or_coalesced_events: u64,
    pub scan_duration_ms: u64,
    pub collection_failures: u64,
    pub active_process_count: usize,
    pub journal_write_duration_ms: u64,
    pub journal: JournalHealthMetrics,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalHealthMetrics {
    pub queue_len: usize,
    pub critical_pending: usize,
    pub informational_coalesced: u64,
    pub last_persisted_sequence: u64,
    pub write_duration_ms: u64,
    pub flush_failures: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MemoryEventDeltaTracker {
    baseline: Option<crate::domain::cgroup::CgroupMemoryEvents>,
}

impl MemoryEventDeltaTracker {
    pub fn update(
        &mut self,
        current: crate::domain::cgroup::CgroupMemoryEvents,
    ) -> MemoryEventDeltas {
        let Some(previous) = self.baseline.replace(current.clone()) else {
            return MemoryEventDeltas::default();
        };
        let reset = current.low < previous.low
            || current.high < previous.high
            || current.max < previous.max
            || current.oom < previous.oom
            || current.oom_kill < previous.oom_kill
            || current.oom_group_kill < previous.oom_group_kill;
        if reset {
            return MemoryEventDeltas {
                counter_reset: true,
                ..MemoryEventDeltas::default()
            };
        }
        MemoryEventDeltas {
            low: current.low - previous.low,
            high: current.high - previous.high,
            max: current.max - previous.max,
            oom: current.oom - previous.oom,
            oom_kill: current.oom_kill - previous.oom_kill,
            oom_group_kill: current.oom_group_kill - previous.oom_group_kill,
            counter_reset: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::MemoryEventDeltaTracker;
    use crate::domain::cgroup::CgroupMemoryEvents;

    #[test]
    fn cumulative_event_deltas_are_not_duplicated_and_reset_is_safe() {
        let mut tracker = MemoryEventDeltaTracker::default();
        assert_eq!(tracker.update(events(2, 1)).oom, 0);
        let delta = tracker.update(events(5, 2));
        assert_eq!(delta.oom, 3);
        assert_eq!(delta.oom_kill, 1);
        assert_eq!(tracker.update(events(5, 2)).oom, 0);
        let reset = tracker.update(events(1, 0));
        assert!(reset.counter_reset);
        assert_eq!(reset.oom, 0);
    }

    fn events(oom: u64, oom_kill: u64) -> CgroupMemoryEvents {
        CgroupMemoryEvents {
            oom,
            oom_kill,
            ..CgroupMemoryEvents::default()
        }
    }
}

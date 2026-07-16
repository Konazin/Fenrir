use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use fenrir::{
    config::{MemoryProtectionConfig, MemoryProtectionExperimentalConfig, MemoryProtectionMode},
    domain::{
        environment::CompatibilityMode,
        memory_protection::{
            build_memory_protection_plan, MemoryProtectionInputs, MemoryProtectionRecommendation,
        },
        policy::PressureState,
        session::{GameSession, SessionLifecycle, SessionMode, SessionProcess},
        telemetry::MetricRates,
    },
    infrastructure::{
        memory_low::{MemoryLowStore, MemoryProtectionExecutor, MemoryWriteGates},
        session_journal::{JournalError, JournalPersistence},
    },
};

const MIB: u64 = 1_048_576;

#[test]
fn simulate_produces_active_plan_without_writing() {
    let store = FakeStore::new(0);
    let (plan, recommendation) = build_memory_protection_plan(&active_config(), &inputs());
    assert!(plan.applicable);
    assert!(matches!(
        recommendation,
        MemoryProtectionRecommendation::IncreaseLow { .. }
    ));
    assert_eq!(store.writes(), 0);
}

#[test]
fn apply_fails_closed_for_non_full_profile_or_incomplete_telemetry() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let journal = RecordingJournal::default();
    let store = FakeStore::new(0);
    let config = active_config();
    let executor = MemoryProtectionExecutor::new(&config, &journal, &store);
    let mut gates = full_gates();
    gates.compatibility = CompatibilityMode::DryRunOnly;
    assert!(executor
        .apply(&mut session, &inputs(), gates, || false)
        .is_err());
    gates = full_gates();
    gates.telemetry_healthy = false;
    assert!(executor
        .apply(&mut session, &inputs(), gates, || false)
        .is_err());
    assert_eq!(store.writes(), 0);
}

#[test]
fn every_active_opt_in_and_session_gate_is_required() {
    let fixture = Fixture::new();
    let journal = RecordingJournal::default();
    let store = FakeStore::new(0);

    let mut session = fixture.session();
    let default_config = MemoryProtectionConfig::default();
    let executor = MemoryProtectionExecutor::new(&default_config, &journal, &store);
    assert!(executor
        .apply(&mut session, &inputs(), full_gates(), || false)
        .is_err());

    let mut config = active_config();
    config.experimental.allow_memory_low_write = false;
    let executor = MemoryProtectionExecutor::new(&config, &journal, &store);
    assert!(executor
        .apply(&mut session, &inputs(), full_gates(), || false)
        .is_err());

    let config = active_config();
    let executor = MemoryProtectionExecutor::new(&config, &journal, &store);
    for gates in [
        MemoryWriteGates {
            runtime_active: false,
            ..full_gates()
        },
        MemoryWriteGates {
            session_lock_held: false,
            ..full_gates()
        },
        MemoryWriteGates {
            session_cgroup_validated: false,
            ..full_gates()
        },
    ] {
        assert!(executor
            .apply(&mut session, &inputs(), gates, || false)
            .is_err());
    }
    session.mode = SessionMode::DryRun;
    assert!(executor
        .apply(&mut session, &inputs(), full_gates(), || false)
        .is_err());
    assert_eq!(store.writes(), 0);
}

#[test]
fn verified_write_and_idempotent_restore_are_journaled() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let journal = RecordingJournal::default();
    let store = FakeStore::new(0);
    let config = active_config();
    let executor = MemoryProtectionExecutor::new(&config, &journal, &store);
    let plan = executor
        .apply(&mut session, &inputs(), full_gates(), || false)
        .expect("apply");
    assert_eq!(store.value(), plan.suggested_low_bytes);
    assert_eq!(
        session.memory_protection.applied_low_bytes,
        Some(plan.suggested_low_bytes)
    );
    assert!(journal.snapshots().len() >= 2);
    executor
        .restore(&mut session, full_gates(), || false)
        .expect("restore");
    assert_eq!(store.value(), 0);
    let writes = store.writes();
    executor
        .restore(&mut session, full_gates(), || false)
        .expect("repeated restore");
    assert_eq!(store.writes(), writes);
}

#[test]
fn divergent_write_and_shutdown_before_write_fail_closed() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let journal = RecordingJournal::default();
    let store = FakeStore::new(0);
    store.diverge_next();
    let config = active_config();
    let executor = MemoryProtectionExecutor::new(&config, &journal, &store);
    assert!(executor
        .apply(&mut session, &inputs(), full_gates(), || false)
        .is_err());
    assert!(!session.memory_protection.errors.is_empty());

    let mut session = fixture.session();
    let store = FakeStore::new(0);
    let executor = MemoryProtectionExecutor::new(&config, &journal, &store);
    assert!(executor
        .apply(&mut session, &inputs(), full_gates(), || true)
        .is_err());
    assert_eq!(store.writes(), 0);
    assert!(session.memory_protection.pending_target_bytes.is_some());
}

#[test]
fn recovery_handles_crash_before_and_after_write_without_overwriting_external_change() {
    let fixture = Fixture::new();
    let config = active_config();

    let before = RecordingJournal::failing_at(1);
    let store = FakeStore::new(0);
    let mut session = fixture.session();
    let executor = MemoryProtectionExecutor::new(&config, &before, &store);
    assert!(executor
        .apply(&mut session, &inputs(), full_gates(), || false)
        .is_err());
    assert_eq!(store.writes(), 0);

    let after = RecordingJournal::failing_at(2);
    let store = FakeStore::new(0);
    let mut session = fixture.session();
    let executor = MemoryProtectionExecutor::new(&config, &after, &store);
    assert!(executor
        .apply(&mut session, &inputs(), full_gates(), || false)
        .is_err());
    assert_eq!(store.value(), 256 * MIB);
    let mut recovered = after
        .snapshots()
        .last()
        .expect("pre-write snapshot")
        .clone();
    let recovery_journal = RecordingJournal::default();
    let recovery = MemoryProtectionExecutor::new(&config, &recovery_journal, &store);
    recovery
        .restore(&mut recovered, full_gates(), || false)
        .expect("recover pending target");
    assert_eq!(store.value(), 0);

    let journal = RecordingJournal::default();
    let mut session = fixture.session();
    let store = FakeStore::new(0);
    let executor = MemoryProtectionExecutor::new(&config, &journal, &store);
    executor
        .apply(&mut session, &inputs(), full_gates(), || false)
        .expect("apply");
    store.set(12345);
    assert!(executor
        .restore(&mut session, full_gates(), || false)
        .is_err());
    assert_eq!(store.value(), 12345);
}

#[derive(Default)]
struct RecordingJournal {
    snapshots: Mutex<Vec<GameSession>>,
    calls: Mutex<usize>,
    fail_at: Option<usize>,
}

impl RecordingJournal {
    fn failing_at(call: usize) -> Self {
        Self {
            fail_at: Some(call),
            ..Self::default()
        }
    }

    fn snapshots(&self) -> Vec<GameSession> {
        self.snapshots.lock().expect("snapshots").clone()
    }
}

impl JournalPersistence for RecordingJournal {
    fn persist(&self, session: &GameSession) -> Result<PathBuf, JournalError> {
        let mut calls = self.calls.lock().expect("calls");
        *calls += 1;
        if self.fail_at == Some(*calls) {
            return Err(JournalError::Corrupted(
                "injected checkpoint crash".to_owned(),
            ));
        }
        self.snapshots
            .lock()
            .expect("snapshots")
            .push(session.clone());
        Ok(PathBuf::from("/tmp/memory-low-test-journal"))
    }
}

struct FakeStore {
    value: Mutex<u64>,
    writes: Mutex<usize>,
    diverge: Mutex<bool>,
}

impl FakeStore {
    fn new(value: u64) -> Self {
        Self {
            value: Mutex::new(value),
            writes: Mutex::new(0),
            diverge: Mutex::new(false),
        }
    }

    fn value(&self) -> u64 {
        *self.value.lock().expect("value")
    }
    fn set(&self, value: u64) {
        *self.value.lock().expect("value") = value;
    }
    fn writes(&self) -> usize {
        *self.writes.lock().expect("writes")
    }
    fn diverge_next(&self) {
        *self.diverge.lock().expect("diverge") = true;
    }
}

impl MemoryLowStore for FakeStore {
    fn read(&self, _path: &Path) -> anyhow::Result<u64> {
        Ok(self.value())
    }

    fn write(&self, _path: &Path, value: u64) -> anyhow::Result<()> {
        *self.writes.lock().expect("writes") += 1;
        let diverge = std::mem::take(&mut *self.diverge.lock().expect("diverge"));
        self.set(if diverge {
            value.saturating_add(1)
        } else {
            value
        });
        Ok(())
    }
}

struct Fixture {
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(directory.path().join("fenrir-memory-test")).expect("cgroup dir");
        Self { directory }
    }

    fn session(&self) -> GameSession {
        let process = SessionProcess {
            pid: 100,
            start_time_ticks: 10,
            uid: 1000,
            command: "game".to_owned(),
            original_cgroup: self.directory.path().to_path_buf(),
            approved_for_move: true,
            moved: true,
            moved_unix_seconds: Some(1),
        };
        let mut session = GameSession::new(
            "fenrir-memory-test".to_owned(),
            process.pid,
            process.start_time_ticks,
            process.uid,
            self.directory.path().join("fenrir-memory-test"),
            SessionMode::Active,
            1,
            vec![process],
        )
        .expect("session");
        session
            .transition(SessionLifecycle::Prepared)
            .expect("prepared");
        session
            .transition(SessionLifecycle::Running)
            .expect("running");
        session
    }
}

fn active_config() -> MemoryProtectionConfig {
    MemoryProtectionConfig {
        enabled: true,
        mode: MemoryProtectionMode::Active,
        experimental: MemoryProtectionExperimentalConfig {
            allow_memory_low_write: true,
        },
        ..MemoryProtectionConfig::default()
    }
}

fn full_gates() -> MemoryWriteGates {
    MemoryWriteGates {
        compatibility: CompatibilityMode::Full,
        runtime_active: true,
        session_lock_held: true,
        telemetry_healthy: true,
        session_cgroup_validated: true,
    }
}

fn inputs() -> MemoryProtectionInputs {
    MemoryProtectionInputs {
        total_ram_bytes: 8 * 1024 * MIB,
        mem_available_bytes: 1024 * MIB,
        swap_total_bytes: 2 * 1024 * MIB,
        swap_used_bytes: 512 * MIB,
        current_low_bytes: 0,
        original_low_bytes: 0,
        game_current_bytes: 1024 * MIB,
        memory_outside_cgroup_bytes: 2 * 1024 * MIB,
        global_psi_some_avg10: Some(1.0),
        cgroup_psi_some_avg10: Some(1.0),
        rates: MetricRates {
            memory_growth_bytes_per_second: 1,
            ..MetricRates::default()
        },
        integrated_gpu: false,
        state: PressureState::Critical,
        telemetry_healthy: true,
        seconds_since_adjustment: None,
        recovery_stable: false,
    }
}

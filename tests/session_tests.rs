use std::{
    collections::VecDeque,
    fs,
    path::Path,
    path::PathBuf,
    sync::Mutex,
    thread,
    time::{Duration, SystemTime},
};

use fenrir::{
    actions::cgroup_actions::CgroupExecutor,
    app::session::build_session_plan,
    config::{CgroupMode, Config, JournalRetentionConfig},
    domain::{
        cgroup::CgroupCapabilities,
        process::ProcessIdentity,
        session::{
            classify_rollback_membership, unix_seconds, AppliedActionRecord, GameSession,
            PlannedAction, RollbackMembership, RollbackStatus, SessionError, SessionLifecycle,
            SessionMode, SessionProcess,
        },
    },
    infrastructure::{
        journal_writer::{JournalWriterFault, JournalWriterHandle},
        procfs::ProcessCollector,
        session_journal::{
            current_effective_uid, CompactionFault, JournalError, JournalPersistence,
            SessionJournal,
        },
    },
};

#[test]
fn journal_compaction_retains_recent_integral_snapshots_and_sequence() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("UID");
    let journal = SessionJournal::at(directory.path().join("sessions"), uid)
        .expect("journal")
        .with_retention(JournalRetentionConfig {
            enabled: true,
            max_file_size_mb: 16,
            max_checkpoints: 8,
            compact_after_checkpoints: 4,
            keep_recent_checkpoints: 2,
        });
    let mut session = sample_session(SessionMode::DryRun);
    for value in 1..=4 {
        session.rollback_errors.push(format!("evidence-{value}"));
        journal.save(&session).expect("checkpoint");
    }
    assert_eq!(journal.checkpoint_count(&session.id).expect("count"), 2);
    assert_eq!(
        journal.last_sequence(&session.id).expect("sequence"),
        Some(4)
    );
    assert_eq!(journal.load(&session.id).expect("recovery"), session);
    journal.save(&session).expect("monotonic after compaction");
    assert_eq!(
        journal.last_sequence(&session.id).expect("sequence"),
        Some(5)
    );
}

#[test]
fn journal_compaction_faults_preserve_a_recoverable_checkpoint() {
    for fault in [
        CompactionFault::DiskFull,
        CompactionFault::SyncTemporary,
        CompactionFault::Rename,
        CompactionFault::CrashBeforeRename,
        CompactionFault::CrashAfterRename,
        CompactionFault::SyncDirectory,
    ] {
        let directory = tempdir().expect("temporary directory");
        let uid = current_effective_uid().expect("UID");
        let journal = SessionJournal::at(directory.path().join("sessions"), uid)
            .expect("journal")
            .with_retention(JournalRetentionConfig {
                enabled: true,
                max_file_size_mb: 16,
                max_checkpoints: 4,
                compact_after_checkpoints: 2,
                keep_recent_checkpoints: 1,
            });
        let mut session = sample_session(SessionMode::DryRun);
        journal.save(&session).expect("first checkpoint");
        session.rollback_errors.push(format!("fault-{fault:?}"));
        journal.inject_compaction_fault(fault);
        assert!(
            journal.save(&session).is_err(),
            "fault {fault:?} must surface"
        );
        assert_eq!(
            journal.load(&session.id).expect("last valid snapshot"),
            session
        );
        assert_eq!(
            journal.last_sequence(&session.id).expect("sequence"),
            Some(2)
        );
    }
}

#[test]
fn abandoned_compaction_temporary_does_not_override_recovery() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("UID");
    let journal = SessionJournal::at(directory.path().join("sessions"), uid)
        .expect("journal")
        .with_retention(JournalRetentionConfig {
            enabled: true,
            max_file_size_mb: 16,
            max_checkpoints: 4,
            compact_after_checkpoints: 2,
            keep_recent_checkpoints: 1,
        });
    let session = sample_session(SessionMode::DryRun);
    journal.save(&session).expect("first checkpoint");
    journal.inject_compaction_fault(CompactionFault::CrashBeforeRename);
    assert!(journal.save(&session).is_err());
    assert!(fs::read_dir(journal.directory())
        .expect("directory")
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_string_lossy().contains(".compact.")));
    assert_eq!(journal.load(&session.id).expect("recovery"), session);
}

#[test]
fn critical_checkpoint_waits_for_compaction_and_remains_monotonic() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("UID");
    let journal = SessionJournal::at(directory.path().join("sessions"), uid)
        .expect("journal")
        .with_retention(JournalRetentionConfig {
            enabled: true,
            max_file_size_mb: 16,
            max_checkpoints: 4,
            compact_after_checkpoints: 2,
            keep_recent_checkpoints: 1,
        });
    let writer =
        JournalWriterHandle::start(journal.clone(), "fenrir-test", 2, Duration::from_secs(2))
            .expect("writer");
    let session = sample_session(SessionMode::DryRun);
    writer.persist(&session).expect("first");
    let second = writer.clone();
    let snapshot = session.clone();
    let thread = thread::spawn(move || second.persist(&snapshot));
    writer.persist(&session).expect("queued critical");
    thread
        .join()
        .expect("join")
        .expect("critical after compaction");
    writer.shutdown().expect("shutdown");
    assert_eq!(
        journal.last_sequence(&session.id).expect("sequence"),
        Some(3)
    );
    assert_eq!(journal.load(&session.id).expect("load"), session);
}
use tempfile::tempdir;

#[test]
fn creates_and_transitions_pure_session() {
    let mut session = sample_session(SessionMode::DryRun);

    session
        .transition(SessionLifecycle::Prepared)
        .expect("created to prepared");
    session
        .transition(SessionLifecycle::Running)
        .expect("prepared to running");
    session
        .transition(SessionLifecycle::Stopping)
        .expect("running to stopping");
    session
        .transition(SessionLifecycle::RolledBack)
        .expect("stopping to rolled back");

    assert_eq!(session.lifecycle, SessionLifecycle::RolledBack);
}

#[test]
fn rollback_membership_classification_is_deterministic() {
    let original = Path::new("/sys/fs/cgroup/original");
    let session = Path::new("/sys/fs/cgroup/fenrir-test");

    assert_eq!(
        classify_rollback_membership(original, original, session),
        RollbackMembership::AlreadyOriginal
    );
    assert_eq!(
        classify_rollback_membership(session, original, session),
        RollbackMembership::InSessionRoot
    );
    assert_eq!(
        classify_rollback_membership(
            Path::new("/sys/fs/cgroup/fenrir-test/child"),
            original,
            session,
        ),
        RollbackMembership::InSessionSubgroup
    );
    assert!(matches!(
        classify_rollback_membership(Path::new("/sys/fs/cgroup/admin-moved"), original, session,),
        RollbackMembership::MovedExternally(_)
    ));
}

#[test]
fn rejects_invalid_session_id_and_transition() {
    let process = sample_process();
    let invalid = GameSession::new(
        "../escape".to_owned(),
        process.pid,
        process.start_time_ticks,
        process.uid,
        PathBuf::from("/tmp/escape"),
        SessionMode::DryRun,
        1,
        vec![process],
    );
    assert_eq!(invalid, Err(SessionError::InvalidId));

    let mut session = sample_session(SessionMode::DryRun);
    assert!(matches!(
        session.transition(SessionLifecycle::Attached),
        Err(SessionError::InvalidTransition { .. })
    ));
}

#[test]
fn journal_round_trip_is_atomic_and_private() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("current UID");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    let mut session = sample_session(SessionMode::DryRun);
    session.applied_actions.push(AppliedActionRecord {
        action: PlannedAction::CreateDirectory {
            path: session.cgroup_path.clone(),
        },
        applied_unix_seconds: unix_seconds(),
    });

    let path = journal.save(&session).expect("save session");
    let loaded = journal.load(&session.id).expect("load session");

    assert_eq!(loaded, session);
    assert_eq!(
        journal.list_session_ids().expect("list journals"),
        vec![session.id.clone()]
    );
    let mode = std::os::unix::fs::MetadataExt::mode(&fs::metadata(path).expect("journal metadata"));
    assert_eq!(mode & 0o077, 0);
}

#[test]
fn rejects_corrupted_journal_invalid_id_and_wrong_owner() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("current UID");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    let session = sample_session(SessionMode::DryRun);
    let path = journal.save(&session).expect("save session");
    fs::write(&path, "not valid = [").expect("corrupt journal");

    assert_eq!(
        journal
            .load(&session.id)
            .expect("recover from checkpoint after snapshot corruption"),
        session
    );
    assert!(matches!(
        journal.load("../escape"),
        Err(JournalError::InvalidSessionId)
    ));

    let mut wrong_owner = sample_session(SessionMode::DryRun);
    wrong_owner.owner_uid = uid.saturating_add(1);
    assert!(matches!(
        journal.save(&wrong_owner),
        Err(JournalError::SessionOwnerMismatch { .. })
    ));

    let foreign_directory = directory.path().join("foreign-sessions");
    fs::create_dir(&foreign_directory).expect("create foreign directory fixture");
    assert!(matches!(
        SessionJournal::at(foreign_directory, uid.saturating_add(1)),
        Err(JournalError::UnsafeDirectory { .. })
    ));
}

#[test]
fn recovery_uses_last_valid_checkpoint_and_preserves_corrupt_tail() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("current UID");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    let first = sample_session(SessionMode::DryRun);
    journal
        .save_checkpoint(1, &first)
        .expect("first checkpoint");
    let mut second = first.clone();
    second.updated_unix_seconds = second.updated_unix_seconds.saturating_add(1);
    journal
        .save_checkpoint(2, &second)
        .expect("second checkpoint");
    let checkpoint = journal.directory().join("fenrir-test.checkpoints");
    let source = fs::read_to_string(&checkpoint).expect("checkpoint source");
    let second_offset = source
        .match_indices("FENRIR_JOURNAL_V1")
        .nth(1)
        .expect("second record")
        .0;
    fs::write(&checkpoint, &source.as_bytes()[..second_offset + 12]).expect("truncate tail");

    assert_eq!(journal.load("fenrir-test").expect("last valid"), first);
    assert!(matches!(
        journal.save_checkpoint(3, &second),
        Err(JournalError::Corrupted(_))
    ));
    assert!(!fs::read_to_string(checkpoint)
        .expect("preserved source")
        .ends_with('\n'));
}

#[test]
fn journal_rejects_checksum_damage_and_sequence_regression() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("current UID");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    let session = sample_session(SessionMode::DryRun);
    journal.save_checkpoint(1, &session).expect("checkpoint");
    assert!(matches!(
        journal.save_checkpoint(1, &session),
        Err(JournalError::SequenceRegression { .. })
    ));
    let checkpoint = journal.directory().join("fenrir-test.checkpoints");
    let mut source = fs::read_to_string(&checkpoint)
        .expect("source")
        .into_bytes();
    let checksum = "FENRIR_JOURNAL_V1 1 ".len();
    source[checksum] = if source[checksum] == b'0' { b'1' } else { b'0' };
    fs::write(&checkpoint, source).expect("damage checksum");
    assert!(matches!(
        journal.load("fenrir-test"),
        Err(JournalError::Corrupted(_))
    ));
}

#[test]
fn dedicated_writer_orders_critical_checkpoints_and_drains_shutdown() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("current UID");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    let writer =
        JournalWriterHandle::start(journal.clone(), "fenrir-test", 2, Duration::from_secs(1))
            .expect("writer");
    let mut session = sample_session(SessionMode::DryRun);
    writer.persist(&session).expect("checkpoint one");
    session.updated_unix_seconds = session.updated_unix_seconds.saturating_add(1);
    writer.persist(&session).expect("checkpoint two");
    writer.shutdown().expect("drained shutdown");

    assert_eq!(
        journal.last_sequence("fenrir-test").expect("sequence"),
        Some(2)
    );
    assert_eq!(journal.load("fenrir-test").expect("latest"), session);
}

#[test]
fn journal_backpressure_coalesces_only_informational_checkpoints() {
    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("current UID");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    let writer = JournalWriterHandle::start_with_faults(
        journal,
        "fenrir-test",
        1,
        Duration::from_secs(1),
        VecDeque::from([JournalWriterFault::Delay(Duration::from_millis(80))]),
    )
    .expect("writer");
    let session = sample_session(SessionMode::DryRun);
    writer.informational_checkpoint(session.clone());
    thread::sleep(Duration::from_millis(10));
    writer.informational_checkpoint(session.clone());
    writer.informational_checkpoint(session.clone());
    writer
        .persist(&session)
        .expect("critical checkpoint must wait rather than be discarded");
    assert!(writer.health().informational_coalesced >= 1);
    writer.shutdown().expect("shutdown");
}

#[test]
fn journal_propagates_permission_removed_during_execution() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("current UID");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    fs::set_permissions(journal.directory(), fs::Permissions::from_mode(0o500))
        .expect("remove write permission");
    let result = journal.save(&sample_session(SessionMode::DryRun));
    fs::set_permissions(journal.directory(), fs::Permissions::from_mode(0o700))
        .expect("restore cleanup permission");
    assert!(matches!(result, Err(JournalError::Io { .. })));
}

#[test]
fn journal_faults_propagate_disk_rename_exit_and_timeout_failures() {
    for error in ["disk full", "rename failed", "sync_all failed"] {
        let directory = tempdir().expect("temporary directory");
        let uid = current_effective_uid().expect("current UID");
        let journal =
            SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
        let writer = JournalWriterHandle::start_with_faults(
            journal,
            "fenrir-test",
            1,
            Duration::from_millis(100),
            VecDeque::from([JournalWriterFault::FailNext(error.to_owned())]),
        )
        .expect("writer");
        assert!(writer
            .persist(&sample_session(SessionMode::DryRun))
            .is_err());
        assert_eq!(writer.health().flush_failures, 1);
        writer.shutdown().expect("shutdown after injected failure");
    }

    let directory = tempdir().expect("temporary directory");
    let uid = current_effective_uid().expect("current UID");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    let exited = JournalWriterHandle::start_with_faults(
        journal,
        "fenrir-test",
        1,
        Duration::from_millis(20),
        VecDeque::from([JournalWriterFault::Exit]),
    )
    .expect("writer");
    assert!(exited
        .persist(&sample_session(SessionMode::DryRun))
        .is_err());

    let directory = tempdir().expect("temporary directory");
    let journal =
        SessionJournal::at(directory.path().join("sessions"), uid).expect("create journal");
    let slow = JournalWriterHandle::start_with_faults(
        journal,
        "fenrir-test",
        1,
        Duration::from_millis(10),
        VecDeque::from([JournalWriterFault::Delay(Duration::from_millis(60))]),
    )
    .expect("writer");
    assert!(slow.persist(&sample_session(SessionMode::DryRun)).is_err());
    thread::sleep(Duration::from_millis(80));
    slow.shutdown()
        .expect("shutdown after slow write completed");
}

#[test]
fn session_plan_rejects_reused_or_ended_initial_pid() {
    let directory = tempdir().expect("temporary directory");
    let proc_root = directory.path().join("proc");
    let cgroup_base = directory.path().join("cgroup/current");
    fs::create_dir_all(&proc_root).expect("create proc root");
    fs::create_dir_all(&cgroup_base).expect("create cgroup base");
    let uid = current_effective_uid().expect("current UID");
    write_process(&proc_root, 100, 2, 1_000, 100, uid, "/current");
    let collector = ProcessCollector::with_proc_root(&proc_root, 100).expect("collector");
    let metrics = collector.collect().expect("process metrics");
    let capabilities = capabilities(directory.path().join("cgroup"), cgroup_base, true);
    let config = Config::default();

    write_process(&proc_root, 100, 2, 2_000, 100, uid, "/current");
    let reused = build_session_plan(
        &collector,
        &metrics,
        &capabilities,
        &config.cgroup,
        SessionMode::DryRun,
        uid,
    )
    .expect_err("PID reuse must fail");
    assert!(reused.to_string().contains("reused"));

    fs::remove_dir_all(proc_root.join("100")).expect("remove process fixture");
    assert!(build_session_plan(
        &collector,
        &metrics,
        &capabilities,
        &config.cgroup,
        SessionMode::DryRun,
        uid,
    )
    .is_err());
}

#[test]
fn dry_run_plan_with_multiple_processes_performs_no_writes() {
    let directory = tempdir().expect("temporary directory");
    let proc_root = directory.path().join("proc");
    let cgroup_base = directory.path().join("cgroup/current");
    fs::create_dir_all(&proc_root).expect("create proc root");
    fs::create_dir_all(&cgroup_base).expect("create cgroup base");
    let uid = current_effective_uid().expect("current UID");
    write_process(&proc_root, 100, 2, 1_000, 100, uid, "/current");
    write_process(&proc_root, 101, 100, 1_001, 200, uid, "/current");
    let collector = ProcessCollector::with_proc_root(&proc_root, 100).expect("collector");
    let metrics = collector.collect().expect("process metrics");
    let capabilities = capabilities(directory.path().join("cgroup"), cgroup_base.clone(), true);
    let config = Config::default();

    let plan = build_session_plan(
        &collector,
        &metrics,
        &capabilities,
        &config.cgroup,
        SessionMode::DryRun,
        uid,
    )
    .expect("dry-run plan");

    assert_eq!(plan.session.known_processes.len(), 2);
    assert_eq!(
        plan.actions
            .iter()
            .filter(|action| matches!(
                action,
                fenrir::domain::session::PlannedAction::MoveProcess { .. }
            ))
            .count(),
        2
    );
    assert!(!plan.session.cgroup_path.exists());
}

#[test]
fn plan_falls_back_to_observation_without_permission_or_memory_controller() {
    let directory = tempdir().expect("temporary directory");
    let proc_root = directory.path().join("proc");
    fs::create_dir_all(&proc_root).expect("create proc root");
    let uid = current_effective_uid().expect("current UID");
    write_process(&proc_root, 100, 2, 1_000, 100, uid, "/current");
    let collector = ProcessCollector::with_proc_root(&proc_root, 100).expect("collector");
    let metrics = collector.collect().expect("process metrics");
    let mount = directory.path().join("cgroup");
    let current = mount.join("current");
    let mut capabilities = capabilities(mount, current, false);
    capabilities.writable_base = None;
    capabilities.can_create_subgroup = false;
    let config = Config::default();

    let plan = build_session_plan(
        &collector,
        &metrics,
        &capabilities,
        &config.cgroup,
        SessionMode::DryRun,
        uid,
    )
    .expect("observational fallback plan");

    assert_eq!(plan.session.mode, SessionMode::ObserveOnly);
    assert!(plan.actions.is_empty());
    assert!(plan.risks.iter().any(|risk| risk.contains("writable base")));
    assert!(plan
        .risks
        .iter()
        .any(|risk| risk.contains("memory controller")));
}

#[test]
fn rollback_is_partial_on_nonempty_cgroup_and_repeated_call_is_idempotent() {
    let directory = tempdir().expect("temporary directory");
    let base = directory.path().join("base");
    let target = base.join("fenrir-test");
    let proc_root = directory.path().join("proc");
    fs::create_dir_all(&target).expect("create fake cgroup");
    fs::create_dir_all(&proc_root).expect("create fake proc");
    fs::write(target.join("cgroup.procs"), "999\n").expect("write membership");
    let mut session = sample_session(SessionMode::Active);
    session.cgroup_path = target;
    session.known_processes[0].moved = true;
    session
        .transition(SessionLifecycle::Prepared)
        .expect("prepare session");
    let capabilities = CgroupCapabilities {
        v2_available: true,
        mount_root: Some(PathBuf::from("/")),
        mount_point: Some(base.clone()),
        writable_base: Some(base),
        ..CgroupCapabilities::default()
    };
    let identity = ProcessIdentity {
        pid: session.initial_pid,
        start_time_ticks: session.initial_start_time_ticks,
        uid: session.owner_uid,
    };
    let collector = ProcessCollector::with_identity(proc_root, identity);
    let mut config = Config::default();
    config.cgroup.mode = CgroupMode::Active;
    let executor = CgroupExecutor::new(&capabilities, &config.cgroup, &collector);

    let first = executor.rollback(&mut session).expect("rollback result");
    let errors_after_first = session.rollback_errors.len();
    let second = executor.rollback(&mut session).expect("repeated rollback");

    assert_eq!(first, RollbackStatus::Partial);
    assert_eq!(second, RollbackStatus::Partial);
    assert_eq!(session.rollback_errors.len(), errors_after_first);
}

#[test]
fn active_create_is_confined_to_the_discovered_fake_base() {
    let directory = tempdir().expect("temporary directory");
    let mount = directory.path().join("cgroup");
    let base = mount.join("delegated");
    fs::create_dir_all(&base).expect("create delegated base");
    let mut session = sample_session(SessionMode::Active);
    session.cgroup_path = base.join(&session.id);
    session
        .transition(SessionLifecycle::Prepared)
        .expect("prepare session");
    let capabilities = CgroupCapabilities {
        v2_available: true,
        mount_root: Some(PathBuf::from("/")),
        mount_point: Some(mount),
        writable_base: Some(base),
        can_create_subgroup: true,
        ..CgroupCapabilities::default()
    };
    let mut config = Config::default();
    config.cgroup.mode = CgroupMode::Active;
    let identity = ProcessIdentity {
        pid: session.initial_pid,
        start_time_ticks: session.initial_start_time_ticks,
        uid: session.owner_uid,
    };
    let collector = ProcessCollector::with_identity(directory.path().join("proc"), identity);
    let executor = CgroupExecutor::new(&capabilities, &config.cgroup, &collector);

    executor.create(&mut session).expect("create fake cgroup");

    assert!(session.cgroup_path.is_dir());
    assert!(session
        .applied_actions
        .iter()
        .any(|record| matches!(record.action, PlannedAction::CreateDirectory { .. })));
}

#[test]
fn critical_checkpoint_is_confirmed_before_and_after_cgroup_creation() {
    let directory = tempdir().expect("temporary directory");
    let mount = directory.path().join("cgroup");
    let base = mount.join("delegated");
    fs::create_dir_all(&base).expect("delegated base");
    let mut session = sample_session(SessionMode::Active);
    session.cgroup_path = base.join(&session.id);
    session
        .transition(SessionLifecycle::Prepared)
        .expect("prepared");
    let capabilities = writable_capabilities(mount, base);
    let mut config = Config::default();
    config.cgroup.mode = CgroupMode::Active;
    let collector = ProcessCollector::with_identity(
        directory.path().join("proc"),
        ProcessIdentity {
            pid: session.initial_pid,
            start_time_ticks: session.initial_start_time_ticks,
            uid: session.owner_uid,
        },
    );
    let journal = RecordingJournal::default();
    CgroupExecutor::with_journal(&capabilities, &config.cgroup, &collector, &journal)
        .create(&mut session)
        .expect("create with ordered journal");
    let checkpoints = journal.snapshots.lock().expect("snapshots");
    assert_eq!(checkpoints.len(), 2);
    assert!(checkpoints[0].applied_actions.is_empty());
    assert!(matches!(
        checkpoints[1]
            .applied_actions
            .last()
            .map(|record| &record.action),
        Some(PlannedAction::CreateDirectory { .. })
    ));
}

#[test]
fn failed_pre_checkpoint_prevents_mutation_and_failed_post_keeps_pre_checkpoint() {
    let run = |fail_at: usize| {
        let directory = tempdir().expect("temporary directory");
        let mount = directory.path().join("cgroup");
        let base = mount.join("delegated");
        fs::create_dir_all(&base).expect("delegated base");
        let mut session = sample_session(SessionMode::Active);
        session.cgroup_path = base.join(&session.id);
        session
            .transition(SessionLifecycle::Prepared)
            .expect("prepared");
        let target = session.cgroup_path.clone();
        let capabilities = writable_capabilities(mount, base);
        let mut config = Config::default();
        config.cgroup.mode = CgroupMode::Active;
        let collector = ProcessCollector::with_identity(
            directory.path().join("proc"),
            ProcessIdentity {
                pid: session.initial_pid,
                start_time_ticks: session.initial_start_time_ticks,
                uid: session.owner_uid,
            },
        );
        let journal = RecordingJournal {
            fail_at: Some(fail_at),
            ..RecordingJournal::default()
        };
        let result =
            CgroupExecutor::with_journal(&capabilities, &config.cgroup, &collector, &journal)
                .create(&mut session);
        (result, target, journal, directory)
    };

    let (before, target, journal, _directory) = run(1);
    assert!(before.is_err());
    assert!(!target.exists());
    assert!(journal.snapshots.lock().expect("snapshots").is_empty());

    let (after, target, journal, _directory) = run(2);
    assert!(after.is_err());
    assert!(target.exists());
    let checkpoints = journal.snapshots.lock().expect("snapshots");
    assert_eq!(checkpoints.len(), 1);
    assert!(checkpoints[0].applied_actions.is_empty());
}

#[derive(Default)]
struct RecordingJournal {
    snapshots: Mutex<Vec<GameSession>>,
    fail_at: Option<usize>,
}

impl JournalPersistence for RecordingJournal {
    fn persist(&self, session: &GameSession) -> Result<PathBuf, JournalError> {
        let next = self.snapshots.lock().expect("snapshots").len() + 1;
        if self.fail_at == Some(next) {
            return Err(JournalError::Corrupted(
                "injected checkpoint failure".to_owned(),
            ));
        }
        self.snapshots
            .lock()
            .expect("snapshots")
            .push(session.clone());
        Ok(PathBuf::from("/tmp/recording-journal"))
    }
}

fn writable_capabilities(mount: PathBuf, base: PathBuf) -> CgroupCapabilities {
    CgroupCapabilities {
        v2_available: true,
        mount_root: Some(PathBuf::from("/")),
        mount_point: Some(mount),
        writable_base: Some(base),
        can_create_subgroup: true,
        can_move_processes: true,
        ..CgroupCapabilities::default()
    }
}

fn sample_session(mode: SessionMode) -> GameSession {
    let process = sample_process();
    GameSession::new(
        "fenrir-test".to_owned(),
        process.pid,
        process.start_time_ticks,
        process.uid,
        PathBuf::from("/tmp/fenrir-test"),
        mode,
        SystemTime::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_secs(),
        vec![process],
    )
    .expect("valid sample session")
}

fn sample_process() -> SessionProcess {
    SessionProcess {
        pid: 100,
        start_time_ticks: 1_000,
        uid: current_effective_uid().expect("current UID"),
        command: "game".to_owned(),
        original_cgroup: PathBuf::from("/tmp/original"),
        approved_for_move: true,
        moved: false,
        moved_unix_seconds: None,
    }
}

fn capabilities(mount: PathBuf, current: PathBuf, memory: bool) -> CgroupCapabilities {
    CgroupCapabilities {
        v2_available: true,
        mount_root: Some(PathBuf::from("/")),
        mount_point: Some(mount),
        current_cgroup: Some(current.clone()),
        writable_base: Some(current),
        can_create_subgroup: true,
        can_move_processes: true,
        memory_controller_available: memory,
        memory_controller_enabled: memory,
        ..CgroupCapabilities::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn write_process(
    root: &Path,
    pid: u32,
    parent: u32,
    start: u64,
    rss_kib: u64,
    uid: u32,
    cgroup: &str,
) {
    let process = root.join(pid.to_string());
    fs::create_dir_all(&process).expect("create process fixture");
    let mut fields = vec!["S".to_owned(), parent.to_string()];
    fields.extend((5..=21).map(|_| "0".to_owned()));
    fields.push(start.to_string());
    fields.extend(["0".to_owned(), "0".to_owned()]);
    fs::write(
        process.join("stat"),
        format!("{pid} (game-{pid}) {}\n", fields.join(" ")),
    )
    .expect("write stat");
    fs::write(
        process.join("status"),
        format!(
            "Name:\tgame\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nKthread:\t0\nVmRSS:\t{rss_kib} kB\n"
        ),
    )
    .expect("write status");
    fs::write(process.join("cgroup"), format!("0::{cgroup}\n")).expect("write cgroup");
}

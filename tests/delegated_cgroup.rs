use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use fenrir::{
    actions::cgroup_actions::CgroupExecutor,
    app::session::build_session_plan,
    config::{CgroupMode, Config, MemoryProtectionMode},
    domain::{
        environment::CompatibilityMode,
        memory_protection::MemoryProtectionInputs,
        policy::PressureState,
        session::{RollbackStatus, SessionLifecycle, SessionMode},
        telemetry::MetricRates,
    },
    infrastructure::{
        cgroup::collect_cgroup_memory_metrics,
        cgroup_discovery::discover_cgroup_capabilities,
        environment::profile_from_capabilities,
        memory_low::{FsMemoryLowStore, MemoryProtectionExecutor, MemoryWriteGates},
        procfs::ProcessCollector,
        session_journal::{current_effective_uid, SessionJournal},
        system::collect_system_metrics,
    },
};
use tempfile::tempdir;

#[test]
#[ignore = "requires an explicitly delegated writable cgroup v2 scope"]
fn create_attach_rollback_and_remove_in_real_delegated_cgroup() {
    if env::var("FENRIR_REAL_CGROUP_TEST").as_deref() != Ok("1") {
        panic!(
            "refusing active cgroup test without FENRIR_REAL_CGROUP_TEST=1; use scripts/test-delegated-cgroup.sh"
        );
    }
    run_real_delegated_test().expect("real delegated cgroup lifecycle must succeed");
}

#[test]
#[ignore = "requires an explicitly delegated writable cgroup v2 scope"]
fn active_run_captures_late_child_and_rolls_back_on_sigterm() {
    if env::var("FENRIR_REAL_CGROUP_TEST").as_deref() != Ok("1") {
        panic!("refusing active runtime test outside scripts/test-delegated-cgroup.sh");
    }
    run_active_runtime_test().expect("active runtime lifecycle must succeed");
}

#[test]
#[ignore = "requires an explicitly delegated writable cgroup v2 scope"]
fn memory_low_apply_verify_restore_in_real_delegated_cgroup() {
    if env::var("FENRIR_REAL_CGROUP_TEST").as_deref() != Ok("1") {
        panic!("refusing memory.low test outside scripts/test-memory-low.sh");
    }
    run_real_memory_low_test().expect("real delegated memory.low lifecycle must succeed");
}

fn run_real_memory_low_test() -> Result<()> {
    let capabilities = discover_cgroup_capabilities(None)?;
    anyhow::ensure!(
        profile_from_capabilities(&capabilities).compatibility == CompatibilityMode::Full,
        "delegated test does not have a Full compatibility profile"
    );
    let mut child = Command::new("sleep")
        .arg("30")
        .spawn()
        .context("disposable process")?;
    let result = exercise_memory_low(child.id(), &capabilities);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn exercise_memory_low(
    pid: u32,
    capabilities: &fenrir::domain::cgroup::CgroupCapabilities,
) -> Result<()> {
    let collector = ProcessCollector::new(pid)?;
    let metrics = collector.collect()?;
    let mut config = Config::default();
    config.cgroup.mode = CgroupMode::Active;
    config.cgroup.controllers.memory = true;
    config.cgroup.attach_descendants = false;
    config.cgroup.experimental.allow_process_move = true;
    config.runtime.active_enabled = true;
    config.runtime.experimental.allow_active_run = true;
    config.memory_protection.enabled = true;
    config.memory_protection.mode = MemoryProtectionMode::Active;
    config.memory_protection.experimental.allow_memory_low_write = true;
    config.validate()?;
    let mut plan = build_session_plan(
        &collector,
        &metrics,
        capabilities,
        &config.cgroup,
        SessionMode::Active,
        current_effective_uid()?,
    )?;
    let journal_root = tempdir()?;
    let journal = SessionJournal::at(
        journal_root.path().join("sessions"),
        current_effective_uid()?,
    )?;
    journal.save(&plan.session)?;
    let cgroup = CgroupExecutor::with_journal(capabilities, &config.cgroup, &collector, &journal);
    let lifecycle = (|| -> Result<()> {
        cgroup.create(&mut plan.session)?;
        cgroup.attach(&mut plan.session)?;
        plan.session.transition(SessionLifecycle::Running)?;
        journal.save(&plan.session)?;
        let original = fs::read_to_string(plan.session.cgroup_path.join("memory.low"))?
            .trim()
            .parse::<u64>()?;
        let system = collect_system_metrics()?;
        let memory = collect_cgroup_memory_metrics(&plan.session.cgroup_path)?;
        let used = system
            .memory
            .total_bytes
            .saturating_sub(system.memory.available_bytes);
        let inputs = MemoryProtectionInputs {
            total_ram_bytes: system.memory.total_bytes,
            mem_available_bytes: system.memory.available_bytes,
            swap_total_bytes: system.memory.swap_total_bytes,
            swap_used_bytes: system.memory.swap_used_bytes,
            current_low_bytes: original,
            original_low_bytes: original,
            game_current_bytes: memory.current_bytes.max(1),
            memory_outside_cgroup_bytes: used.saturating_sub(memory.current_bytes),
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
        };
        let memory_executor =
            MemoryProtectionExecutor::new(&config.memory_protection, &journal, &FsMemoryLowStore);
        let applied = memory_executor.apply(
            &mut plan.session,
            &inputs,
            MemoryWriteGates {
                compatibility: CompatibilityMode::Full,
                runtime_active: true,
                session_lock_held: true,
                telemetry_healthy: true,
                session_cgroup_validated: true,
            },
            || false,
        )?;
        anyhow::ensure!(
            fs::read_to_string(plan.session.cgroup_path.join("memory.low"))?.trim()
                == applied.suggested_low_bytes.to_string(),
            "memory.low write was not verified"
        );
        memory_executor.restore(
            &mut plan.session,
            MemoryWriteGates {
                compatibility: CompatibilityMode::Full,
                runtime_active: true,
                session_lock_held: true,
                telemetry_healthy: true,
                session_cgroup_validated: true,
            },
            || false,
        )?;
        anyhow::ensure!(
            fs::read_to_string(plan.session.cgroup_path.join("memory.low"))?.trim()
                == original.to_string(),
            "memory.low original was not restored"
        );
        let status = cgroup.rollback(&mut plan.session)?;
        anyhow::ensure!(status == RollbackStatus::Complete);
        let final_session = journal.load(&plan.session.id)?;
        anyhow::ensure!(final_session.rollback_status == RollbackStatus::Complete);
        anyhow::ensure!(
            final_session.memory_protection.restore_status
                == fenrir::domain::session::MemoryLowRestoreStatus::Complete
        );
        Ok(())
    })();
    if lifecycle.is_err() && !plan.session.rollback_already_attempted() {
        let _ = cgroup.rollback(&mut plan.session);
    }
    lifecycle
}

#[test]
#[ignore = "internal helper launched by the delegated runtime test"]
fn process_helper() {
    if env::var("FENRIR_PROCESS_HELPER").as_deref() != Ok("1") {
        return;
    }
    let pid_file = env::var_os("FENRIR_HELPER_PID_FILE").expect("helper PID file");
    thread::sleep(Duration::from_millis(200));
    let mut child = Command::new("sleep").arg("30").spawn().expect("late child");
    fs::write(pid_file, child.id().to_string()).expect("publish late child PID");
    let _ = child.wait();
}

fn run_active_runtime_test() -> Result<()> {
    let capabilities = discover_cgroup_capabilities(None)?;
    let base = capabilities
        .writable_base
        .as_deref()
        .context("no delegated writable base")?;
    let journal = SessionJournal::discover()?;
    let before = journal
        .list_session_ids()?
        .into_iter()
        .collect::<HashSet<_>>();
    let temp = tempdir()?;
    let config_path = temp.path().join("active.toml");
    fs::write(
        &config_path,
        format!(
            "[cgroup]\nmode = \"active\"\nbase_path = {:?}\nattach_descendants = true\n[cgroup.controllers]\nmemory = true\ncpu = false\nio = false\npids = false\n[cgroup.experimental]\nallow_process_move = true\nallow_subtree_control_write = false\n[runtime]\nactive_enabled = true\nshutdown_timeout_seconds = 10\n[runtime.attach]\nmax_rounds = 8\nsettle_delay_ms = 40\nmax_processes_per_round = 32\n[runtime.membership]\nmax_processes_per_cycle = 32\nmax_backlog = 64\n[runtime.experimental]\nallow_active_run = true\n",
            base.display().to_string()
        ),
    )?;

    let child_pid_file = temp.path().join("late-child.pid");
    let mut target = Command::new(env::current_exe()?)
        .args(["--ignored", "--exact", "process_helper", "--nocapture"])
        .env("FENRIR_PROCESS_HELPER", "1")
        .env("FENRIR_HELPER_PID_FILE", &child_pid_file)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .context("start deterministic helper with late child")?;
    let mut fenrir = Command::new(env!("CARGO_BIN_EXE_fenrir"))
        .args([
            "--config",
            config_path.to_str().context("config path encoding")?,
            "run",
            "--pid",
            &target.id().to_string(),
            "--cgroup-mode",
            "active",
        ])
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .context("start active Fenrir runtime")?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let session = loop {
        anyhow::ensure!(
            fenrir.try_wait()?.is_none(),
            "Fenrir runtime exited before the late child was attached"
        );
        let ids = journal.list_session_ids()?;
        if let Some(id) = ids.into_iter().find(|id| !before.contains(id)) {
            let session = journal.load(&id)?;
            if session.known_processes.len() >= 2
                && session.known_processes.iter().all(|process| process.moved)
            {
                break session;
            }
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "runtime did not attach parent and late child"
        );
        thread::sleep(Duration::from_millis(40));
    };
    let shell_pid = std::process::id();
    anyhow::ensure!(
        !session
            .known_processes
            .iter()
            .any(|process| process.pid == shell_pid),
        "test runner was incorrectly captured"
    );
    let late_child_pid = fs::read_to_string(&child_pid_file)?.trim().parse::<u32>()?;
    anyhow::ensure!(
        session
            .known_processes
            .iter()
            .any(|process| process.pid == late_child_pid),
        "published late child was not journaled"
    );
    let members =
        fenrir::infrastructure::cgroup::read_cgroup_members_recursive(&session.cgroup_path)?;
    anyhow::ensure!(
        members.contains(&target.id()),
        "parent membership did not come from cgroup"
    );
    let real_memory =
        fenrir::infrastructure::cgroup::collect_cgroup_memory_metrics(&session.cgroup_path)?;
    anyhow::ensure!(
        real_memory.current_bytes > 0,
        "real memory.current did not report the attached helpers"
    );

    let signal_result = unsafe { libc::kill(fenrir.id() as i32, libc::SIGTERM) };
    anyhow::ensure!(signal_result == 0, "failed to signal Fenrir runtime");
    let status = fenrir.wait()?;
    let _ = target.kill();
    let _ = target.wait();
    anyhow::ensure!(
        status.success(),
        "Fenrir active runtime failed with {status}"
    );
    let final_session = journal.load(&session.id)?;
    anyhow::ensure!(
        final_session.rollback_status == RollbackStatus::Complete,
        "journal rollback was {:?}",
        final_session.rollback_status
    );
    anyhow::ensure!(
        final_session.lifecycle == fenrir::domain::session::SessionLifecycle::RolledBack,
        "journal was not finalized"
    );
    anyhow::ensure!(
        !final_session.cgroup_path.exists(),
        "session cgroup survived rollback"
    );
    exercise_simple_runtime(&config_path, &journal, Some(libc::SIGINT))?;
    exercise_simple_runtime(&config_path, &journal, None)?;
    Ok(())
}

fn exercise_simple_runtime(
    config_path: &Path,
    journal: &SessionJournal,
    signal: Option<i32>,
) -> Result<()> {
    let before = journal
        .list_session_ids()?
        .into_iter()
        .collect::<HashSet<_>>();
    let duration = if signal.is_some() { "30" } else { "1" };
    let mut target = Command::new("sleep").arg(duration).spawn()?;
    let mut fenrir = Command::new(env!("CARGO_BIN_EXE_fenrir"))
        .args([
            "--config",
            config_path.to_str().context("config path encoding")?,
            "run",
            "--pid",
            &target.id().to_string(),
            "--cgroup-mode",
            "active",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let session = loop {
        let ids = journal.list_session_ids()?;
        if let Some(id) = ids.into_iter().find(|id| !before.contains(id)) {
            let session = journal.load(&id)?;
            if session.known_processes.iter().any(|process| process.moved) {
                break session;
            }
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "simple active runtime did not attach"
        );
        thread::sleep(Duration::from_millis(25));
    };
    if let Some(signal) = signal {
        anyhow::ensure!(
            unsafe { libc::kill(fenrir.id() as i32, signal) } == 0,
            "signal failed"
        );
    }
    let exit_deadline = Instant::now() + Duration::from_secs(12);
    let status = loop {
        if let Some(status) = fenrir.try_wait()? {
            break status;
        }
        if Instant::now() >= exit_deadline {
            let _ = fenrir.kill();
            bail!("simple active runtime exceeded shutdown deadline");
        }
        thread::sleep(Duration::from_millis(25));
    };
    let _ = target.kill();
    let _ = target.wait();
    anyhow::ensure!(
        status.success(),
        "simple active runtime failed with {status}"
    );
    let final_session = journal.load(&session.id)?;
    anyhow::ensure!(
        final_session.rollback_status == RollbackStatus::Complete,
        "simple rollback was {:?}",
        final_session.rollback_status
    );
    anyhow::ensure!(
        !final_session.cgroup_path.exists(),
        "simple cgroup survived rollback"
    );
    Ok(())
}

fn run_real_delegated_test() -> Result<()> {
    let capabilities = discover_cgroup_capabilities(None)?;
    anyhow::ensure!(capabilities.v2_available, "cgroups v2 are unavailable");
    anyhow::ensure!(
        capabilities.can_create_subgroup,
        "the test process has no delegated subgroup creation permission"
    );
    anyhow::ensure!(
        capabilities.can_move_processes,
        "the test process has no process movement permission"
    );

    let mut child = Command::new("sleep")
        .arg("30")
        .spawn()
        .context("failed to start disposable test process")?;
    let result = exercise_lifecycle(child.id(), &capabilities);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn exercise_lifecycle(
    pid: u32,
    capabilities: &fenrir::domain::cgroup::CgroupCapabilities,
) -> Result<()> {
    let collector = ProcessCollector::new(pid).context("failed to inspect disposable process")?;
    let metrics = collector.collect()?;
    let mut config = Config::default();
    config.cgroup.mode = CgroupMode::Active;
    config.cgroup.controllers.memory = false;
    config.cgroup.attach_descendants = false;
    config.cgroup.experimental.allow_process_move = true;
    config.validate()?;

    let mut plan = build_session_plan(
        &collector,
        &metrics,
        capabilities,
        &config.cgroup,
        SessionMode::Active,
        current_effective_uid()?,
    )?;
    anyhow::ensure!(
        plan.session.mode == SessionMode::Active,
        "planner unexpectedly downgraded the delegated test"
    );

    let journal_root = tempdir()?;
    let journal = SessionJournal::at(
        journal_root.path().join("sessions"),
        current_effective_uid()?,
    )?;
    journal.save(&plan.session)?;
    let executor = CgroupExecutor::with_journal(capabilities, &config.cgroup, &collector, &journal);

    let lifecycle = (|| -> Result<()> {
        executor.create(&mut plan.session)?;
        anyhow::ensure!(plan.session.cgroup_path.is_dir(), "cgroup was not created");
        executor.attach(&mut plan.session)?;
        let membership = absolute_membership(capabilities, &collector.details(pid)?.cgroup)?;
        anyhow::ensure!(
            membership == plan.session.cgroup_path,
            "process did not enter the Fenrir cgroup"
        );
        let status = executor.rollback(&mut plan.session)?;
        anyhow::ensure!(
            status == RollbackStatus::Complete,
            "rollback was {status:?}"
        );
        anyhow::ensure!(
            !plan.session.cgroup_path.exists(),
            "empty Fenrir cgroup was not removed"
        );
        Ok(())
    })();

    if lifecycle.is_err() && !plan.session.rollback_already_attempted() {
        let _ = executor.rollback(&mut plan.session);
    }
    lifecycle
}

fn absolute_membership(
    capabilities: &fenrir::domain::cgroup::CgroupCapabilities,
    relative: &std::path::Path,
) -> Result<PathBuf> {
    let root = capabilities
        .mount_root
        .as_deref()
        .context("missing mount root")?;
    let mount = capabilities
        .mount_point
        .as_deref()
        .context("missing mount point")?;
    Ok(mount.join(relative.strip_prefix(root)?))
}

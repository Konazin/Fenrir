use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::{
    actions::cgroup_actions::CgroupExecutor,
    app::session::build_session_plan,
    cli::{
        CgroupCommand, SessionCommand, SessionMutationArgs, SessionRecoverArgs, SessionRollbackArgs,
    },
    config::{CgroupMode, Config},
    domain::{
        cgroup::CgroupCapabilities,
        process::ProcessIdentity,
        session::{
            unix_seconds, GameSession, PlannedAction, RollbackStatus, SessionLifecycle,
            SessionMode, SessionPlan,
        },
    },
    infrastructure::{
        cgroup::collect_cgroup_memory_metrics,
        cgroup_discovery::{diagnose_memory_controller, discover_cgroup_capabilities},
        environment::profile_from_capabilities,
        memory_low::{FsMemoryLowStore, MemoryProtectionExecutor, MemoryWriteGates},
        procfs::ProcessCollector,
        session_journal::{current_effective_uid, SessionJournal},
        session_lock::SessionLock,
    },
};

pub fn run_cgroup_command(command: CgroupCommand, config: &Config) -> Result<()> {
    let capabilities = discover(config)?;
    match command {
        CgroupCommand::Inspect => inspect_capabilities(&capabilities),
        CgroupCommand::Doctor => doctor_capabilities(&capabilities),
    }
    Ok(())
}

pub fn run_session_command(command: SessionCommand, config: &Config) -> Result<()> {
    match command {
        SessionCommand::List => list_sessions(config),
        SessionCommand::Inspect { session } => inspect_session(&session, config),
        SessionCommand::Plan { pid } => {
            let (_, _, plan) = prepare_plan(pid, SessionMode::DryRun, config)?;
            print_plan(&plan);
            Ok(())
        }
        SessionCommand::Create(arguments) => create_session(arguments, config),
        SessionCommand::Attach(arguments) => attach_session(arguments, config),
        SessionCommand::Rollback(arguments) => rollback_session(arguments, config),
        SessionCommand::Recover(arguments) => recover_sessions(arguments, config),
    }
}

pub fn warn_incomplete_sessions() {
    let Ok(journal) = SessionJournal::discover() else {
        return;
    };
    let Ok(ids) = journal.list_session_ids() else {
        return;
    };
    for id in ids {
        match journal.load(&id) {
            Ok(session)
                if session.mode == SessionMode::Active && !session.rollback_already_attempted() =>
            {
                tracing::warn!(
                    session = %id,
                    lifecycle = ?session.lifecycle,
                    "incomplete active session found; inspect with 'fenrir session inspect --session <id>' and recover explicitly"
                );
            }
            Err(error) => tracing::warn!(session = %id, %error, "unreadable session journal found"),
            _ => {}
        }
    }
}

fn create_session(arguments: SessionMutationArgs, config: &Config) -> Result<()> {
    let requested_mode = mutation_mode(arguments.active, config)?;
    let (collector, capabilities, mut plan) = prepare_plan(arguments.pid, requested_mode, config)?;
    print_plan(&plan);

    let journal = configured_journal(config)?;
    let _lock = SessionLock::acquire(&journal, &plan.session.id)?;
    if requested_mode != SessionMode::Active {
        let path = journal.save(&plan.session)?;
        println!("Journal: {}", path.display());
        println!(
            "Result: journaled dry-run; journal was persisted, but no cgroup files were written"
        );
        return Ok(());
    }
    if plan.session.mode != SessionMode::Active {
        bail!("active session requested, but capability discovery only permits observation");
    }

    journal.save(&plan.session)?;
    let executor =
        CgroupExecutor::with_journal(&capabilities, &config.cgroup, &collector, &journal);
    if let Err(error) = executor.create(&mut plan.session) {
        let _ = plan.session.transition(SessionLifecycle::Failed);
        journal.save(&plan.session)?;
        return Err(error).context("active session creation failed");
    }
    let path = journal.save(&plan.session)?;
    println!("Created: {}", plan.session.cgroup_path.display());
    println!("Journal: {}", path.display());
    Ok(())
}

fn attach_session(arguments: SessionMutationArgs, config: &Config) -> Result<()> {
    let requested_mode = mutation_mode(arguments.active, config)?;
    let (collector, capabilities, mut plan) = prepare_plan(arguments.pid, requested_mode, config)?;
    print_plan(&plan);

    let journal = configured_journal(config)?;
    let _lock = SessionLock::acquire(&journal, &plan.session.id)?;
    if requested_mode != SessionMode::Active {
        let path = journal.save(&plan.session)?;
        println!("Journal: {}", path.display());
        println!(
            "Result: journaled dry-run; journal was persisted, but no process membership was changed"
        );
        return Ok(());
    }
    if plan.session.mode != SessionMode::Active {
        bail!("active attach requested, but capability discovery only permits observation");
    }

    journal.save(&plan.session)?;
    let executor =
        CgroupExecutor::with_journal(&capabilities, &config.cgroup, &collector, &journal);
    if let Err(error) = executor.create(&mut plan.session) {
        let _ = plan.session.transition(SessionLifecycle::Failed);
        journal.save(&plan.session)?;
        return Err(error).context("failed to create cgroup before attach");
    }
    if let Err(error) = executor.attach(&mut plan.session) {
        journal.save(&plan.session)?;
        return Err(error).context("active process attach failed; session journal was preserved");
    }
    let path = journal.save(&plan.session)?;
    println!(
        "Attached {} process(es)",
        plan.session.known_processes.len()
    );
    println!("Journal: {}", path.display());
    Ok(())
}

fn rollback_session(arguments: SessionRollbackArgs, config: &Config) -> Result<()> {
    let journal = configured_journal(config)?;
    rollback_one(
        &journal,
        &arguments.session,
        arguments.active,
        config,
        "Rollback",
    )
}

fn list_sessions(config: &Config) -> Result<()> {
    let journal = configured_journal(config)?;
    let ids = journal.list_session_ids()?;
    if ids.is_empty() {
        println!(
            "No session journals found in {}",
            journal.directory().display()
        );
        return Ok(());
    }
    println!("SESSION JOURNALS ({})", journal.directory().display());
    for id in ids {
        match journal.load(&id) {
            Ok(session) => println!(
                "{} mode={:?} lifecycle={:?} rollback={:?} pid={} cgroup={}",
                session.id,
                session.mode,
                session.lifecycle,
                session.rollback_status,
                session.initial_pid,
                session.cgroup_path.display()
            ),
            Err(error) => println!("{id} CORRUPTED/UNREADABLE: {error}"),
        }
    }
    Ok(())
}

fn inspect_session(session_id: &str, config: &Config) -> Result<()> {
    let journal = configured_journal(config)?;
    let session = journal.load(session_id)?;
    print_session_details(&session);
    Ok(())
}

fn recover_sessions(arguments: SessionRecoverArgs, config: &Config) -> Result<()> {
    let journal = configured_journal(config)?;
    let ids = if arguments.all {
        journal.list_session_ids()?
    } else {
        arguments.session.into_iter().collect()
    };
    let mut failures = Vec::new();
    for id in ids {
        if let Err(error) = rollback_one(&journal, &id, arguments.active, config, "Recovery") {
            println!("Recovery failed for {id}: {error:#}");
            failures.push(id);
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        bail!("recovery failed for {} session(s)", failures.len())
    }
}

fn configured_journal(config: &Config) -> Result<SessionJournal> {
    Ok(SessionJournal::discover()?.with_retention(config.journal.retention.clone()))
}

fn rollback_one(
    journal: &SessionJournal,
    session_id: &str,
    active: bool,
    config: &Config,
    operation: &str,
) -> Result<()> {
    let _lock = SessionLock::acquire(journal, session_id)?;
    // The journal may have changed while this process waited for the kernel lock.
    let mut session = journal.load(session_id)?;
    print_rollback_plan(&session);
    if !active {
        println!(
            "Result: read-only recovery dry-run; {operation} was evaluated but neither journal nor cgroup was changed"
        );
        return Ok(());
    }
    if config.cgroup.mode != CgroupMode::Active {
        bail!("--active requires cgroup.mode = 'active'");
    }
    if session.rollback_already_attempted() {
        println!(
            "{operation} already recorded as {:?}; no action was repeated",
            session.rollback_status,
        );
        return Ok(());
    }
    if session.mode != SessionMode::Active {
        session.rollback_status = RollbackStatus::Unnecessary;
        session.rollback_unix_seconds = Some(unix_seconds());
        if session.lifecycle != SessionLifecycle::Stopping {
            session.transition(SessionLifecycle::Stopping)?;
        }
        session.transition(SessionLifecycle::RolledBack)?;
        let path = journal.save(&session)?;
        println!("{operation}: Unnecessary");
        println!("Journal: {}", path.display());
        return Ok(());
    }

    let identity = ProcessIdentity {
        pid: session.initial_pid,
        start_time_ticks: session.initial_start_time_ticks,
        uid: session.owner_uid,
    };
    let collector = ProcessCollector::with_identity("/proc", identity);
    let mut capabilities = discover_cgroup_capabilities(session.cgroup_path.parent())?;
    if let Some(parent) = session.cgroup_path.parent() {
        let canonical = parent.canonicalize();
        let authorized = canonical
            .as_ref()
            .is_ok_and(|canonical| capabilities.writable_directories.contains(canonical));
        if !authorized {
            session.rollback_errors.push(
                "journaled session cgroup parent is not a discovered writable cgroup base"
                    .to_owned(),
            );
            session.rollback_status = RollbackStatus::Impossible;
            session.rollback_unix_seconds = Some(unix_seconds());
            let _ = session.transition(SessionLifecycle::Failed);
            let path = journal.save(&session)?;
            println!("{operation}: Impossible");
            println!("Journal: {}", path.display());
            return Ok(());
        }
        capabilities.writable_base = canonical.ok();
    }
    let should_restore_memory = session.memory_protection.original_low_bytes.is_some()
        && ((operation == "Recovery" && config.memory_protection.restore_on_recovery)
            || (operation == "Rollback" && config.memory_protection.restore_on_exit));
    if should_restore_memory {
        let profile = profile_from_capabilities(&capabilities);
        let memory =
            MemoryProtectionExecutor::new(&config.memory_protection, journal, &FsMemoryLowStore);
        if let Err(error) = memory.restore(
            &mut session,
            MemoryWriteGates {
                compatibility: profile.compatibility,
                runtime_active: config.cgroup.mode == CgroupMode::Active,
                session_lock_held: true,
                telemetry_healthy: true,
                session_cgroup_validated: true,
            },
            || false,
        ) {
            session.rollback_errors.push(error.to_string());
            session.rollback_status = RollbackStatus::Partial;
            let _ = session.transition(SessionLifecycle::Failed);
            journal.save(&session)?;
            bail!("memory.low restoration failed; preserving session cgroup and journal: {error}");
        }
    }
    let executor = CgroupExecutor::with_journal(&capabilities, &config.cgroup, &collector, journal);
    let status = executor.rollback(&mut session)?;
    let path = journal.save(&session)?;
    println!("{operation}: {status:?}");
    println!("Journal: {}", path.display());
    if !session.rollback_errors.is_empty() {
        for error in &session.rollback_errors {
            println!("  error: {error}");
        }
    }
    Ok(())
}

fn mutation_mode(active: bool, config: &Config) -> Result<SessionMode> {
    if active {
        if config.cgroup.mode != CgroupMode::Active {
            bail!("--active requires cgroup.mode = 'active' in the configuration");
        }
        Ok(SessionMode::Active)
    } else {
        Ok(SessionMode::DryRun)
    }
}

pub(crate) fn prepare_plan(
    pid: u32,
    mode: SessionMode,
    config: &Config,
) -> Result<(ProcessCollector, CgroupCapabilities, SessionPlan)> {
    let capabilities = discover(config)?;
    let collector =
        ProcessCollector::new(pid).with_context(|| format!("cannot inspect PID {pid}"))?;
    let process = collector
        .collect()
        .context("failed to collect the target process tree")?;
    let owner_uid = current_effective_uid()?;
    let plan = build_session_plan(
        &collector,
        &process,
        &capabilities,
        &config.cgroup,
        mode,
        owner_uid,
    )?;
    Ok((collector, capabilities, plan))
}

pub(crate) fn discover(config: &Config) -> Result<CgroupCapabilities> {
    let explicit = (!config.cgroup.base_path.as_os_str().is_empty())
        .then_some(config.cgroup.base_path.as_path());
    discover_cgroup_capabilities(explicit)
}

fn inspect_capabilities(capabilities: &CgroupCapabilities) {
    println!("CGROUP V2 CAPABILITIES");
    println!(
        "v2 available:                 {}",
        capabilities.v2_available
    );
    print_path("mount root", capabilities.mount_root.as_deref());
    print_path("mount point", capabilities.mount_point.as_deref());
    print_path("current cgroup", capabilities.current_cgroup.as_deref());
    print_path("writable base", capabilities.writable_base.as_deref());
    println!(
        "available controllers:         {}",
        join_set(&capabilities.available_controllers)
    );
    println!(
        "enabled subtree controllers:   {}",
        join_set(&capabilities.enabled_controllers)
    );
    println!(
        "can create subgroup:           {}",
        capabilities.can_create_subgroup
    );
    println!(
        "can move processes:            {}",
        capabilities.can_move_processes
    );
    println!(
        "memory controller available:   {}",
        capabilities.memory_controller_available
    );
    println!(
        "memory controller enabled:     {}",
        capabilities.memory_controller_enabled
    );
    println!(
        "memory events/local/pressure:  {}/{}/{}",
        capabilities.memory_events_available,
        capabilities.memory_local_events_available,
        capabilities.memory_pressure_available
    );
    println!(
        "current members/populated:     {:?}/{:?}",
        capabilities.current_process_count, capabilities.populated
    );
    println!(
        "systemd user session:          {}",
        capabilities.systemd_user_session
    );
    if !capabilities.writable_directories.is_empty() {
        println!("writable directories:");
        for path in &capabilities.writable_directories {
            println!("  {}", path.display());
        }
    }
    for diagnostic in &capabilities.diagnostics {
        println!("diagnostic: {diagnostic}");
    }

    if capabilities.memory_metrics_available {
        if let Some(current) = &capabilities.current_cgroup {
            match collect_cgroup_memory_metrics(current) {
                Ok(metrics) => println!(
                    "memory: current={} peak={:?} oom={} oom_kill={} high_events={}",
                    metrics.current_bytes,
                    metrics.peak_bytes,
                    metrics.oom_events,
                    metrics.oom_kill_events,
                    metrics.high_events
                ),
                Err(error) => println!("memory metrics unavailable: {error:#}"),
            }
        }
    }
}

fn doctor_capabilities(capabilities: &CgroupCapabilities) {
    println!("CGROUP DOCTOR");
    doctor_line(
        if capabilities.v2_available {
            "PASS"
        } else {
            "FAIL"
        },
        "cgroup v2 unified hierarchy",
    );
    doctor_line(
        if capabilities.mount_point.is_some() {
            "PASS"
        } else {
            "FAIL"
        },
        "cgroup2 mount discovery",
    );
    doctor_line(
        if capabilities.memory_controller_available {
            "PASS"
        } else {
            "WARN"
        },
        "memory controller availability",
    );
    doctor_line(
        if capabilities.writable_base.is_some() {
            "PASS"
        } else {
            "WARN"
        },
        "delegated writable base (not required for observe mode)",
    );
    doctor_line(
        if capabilities.can_create_subgroup {
            "PASS"
        } else {
            "WARN"
        },
        "subgroup creation permission",
    );
    doctor_line(
        if capabilities.can_move_processes {
            "PASS"
        } else {
            "WARN"
        },
        "process movement permission",
    );
    doctor_line(
        if capabilities.memory_events_available {
            "PASS"
        } else {
            "WARN"
        },
        "memory/OOM event files",
    );
    doctor_line(
        if capabilities.memory_pressure_available {
            "PASS"
        } else {
            "WARN"
        },
        "per-cgroup memory pressure",
    );
    let memory = diagnose_memory_controller(capabilities, None);
    println!("{:<5} memory.current diagnosis: {:?}", "INFO", memory.state);
    println!("      {}", memory.reason);
    let profile = profile_from_capabilities(capabilities);
    println!("INFO  Compatibility: {:?}", profile.compatibility);
    for reason in profile.reasons {
        println!("      - {reason}");
    }
}

fn print_plan(plan: &SessionPlan) {
    println!("SESSION PLAN");
    println!("Session: {}", plan.session.id);
    println!("Mode: {:?}", plan.session.mode);
    println!("PID: {}", plan.session.initial_pid);
    let root = plan
        .session
        .known_processes
        .iter()
        .find(|process| process.pid == plan.session.initial_pid);
    println!(
        "Process: {}",
        root.map(|process| process.command.as_str())
            .unwrap_or("unavailable")
    );
    println!("Identity validated: {}", plan.identity_validated);
    println!("Target cgroup: {}", plan.session.cgroup_path.display());
    println!("Known processes: {}", plan.session.known_processes.len());
    for process in &plan.session.known_processes {
        println!(
            "  PID {} start={} uid={} from={}",
            process.pid,
            process.start_time_ticks,
            process.uid,
            process.original_cgroup.display()
        );
    }
    println!("Would read:");
    for path in &plan.files_to_read {
        println!("  {}", path.display());
    }
    println!("Would apply:");
    if plan.actions.is_empty() {
        println!("  none (observation-only fallback)");
    } else {
        for action in &plan.actions {
            println!("  {}", describe_action(action));
        }
    }
    println!("Rollback:");
    for action in &plan.rollback_actions {
        println!("  {}", describe_action(action));
    }
    if !plan.risks.is_empty() {
        println!("Risks and limitations:");
        for risk in &plan.risks {
            println!("  {risk}");
        }
    }
}

fn print_rollback_plan(session: &crate::domain::session::GameSession) {
    println!("ROLLBACK PLAN");
    println!("Session: {}", session.id);
    println!("Current status: {:?}", session.rollback_status);
    for process in session
        .known_processes
        .iter()
        .filter(|process| process.moved)
    {
        println!(
            "  move PID {}: {} -> {}",
            process.pid,
            session.cgroup_path.display(),
            process.original_cgroup.display()
        );
    }
    println!("  remove cgroup only after confirming it is empty");
}

fn print_session_details(session: &GameSession) {
    println!("SESSION JOURNAL");
    println!("ID: {}", session.id);
    println!("Mode: {:?}", session.mode);
    println!("Lifecycle: {:?}", session.lifecycle);
    println!("Rollback: {:?}", session.rollback_status);
    println!("Owner UID: {}", session.owner_uid);
    println!(
        "Initial PID/start: {}/{}",
        session.initial_pid, session.initial_start_time_ticks
    );
    println!("Cgroup: {}", session.cgroup_path.display());
    println!(
        "memory.low original/applied/pending/restore: {:?}/{:?}/{:?}/{:?}",
        session.memory_protection.original_low_bytes,
        session.memory_protection.applied_low_bytes,
        session.memory_protection.pending_target_bytes,
        session.memory_protection.restore_status,
    );
    println!(
        "Created/updated/rollback: {}/{}/{:?}",
        session.created_unix_seconds, session.updated_unix_seconds, session.rollback_unix_seconds
    );
    println!("Processes:");
    for process in &session.known_processes {
        println!(
            "  pid={} start={} uid={} approved={} moved={} original={} command={}",
            process.pid,
            process.start_time_ticks,
            process.uid,
            process.approved_for_move,
            process.moved,
            process.original_cgroup.display(),
            process.command
        );
    }
    println!("Applied actions:");
    for record in &session.applied_actions {
        println!(
            "  at={} {}",
            record.applied_unix_seconds,
            describe_action(&record.action)
        );
    }
    if !session.rollback_errors.is_empty() {
        println!("Rollback errors:");
        for error in &session.rollback_errors {
            println!("  {error}");
        }
    }
}

fn describe_action(action: &PlannedAction) -> String {
    match action {
        PlannedAction::CreateDirectory { path } => format!("create directory {}", path.display()),
        PlannedAction::EnableController { controller } => {
            format!("enable controller {controller}")
        }
        PlannedAction::MoveProcess { pid, from, to } => {
            format!("move PID {pid}: {} -> {}", from.display(), to.display())
        }
        PlannedAction::WriteValue { path, value } => {
            format!("write {} <- {value}", path.display())
        }
        PlannedAction::RemoveDirectory { path } => {
            format!("remove empty directory {}", path.display())
        }
    }
}

fn print_path(label: &str, path: Option<&Path>) {
    println!(
        "{label:<29} {}",
        path.map_or_else(
            || "unavailable".to_owned(),
            |path| path.display().to_string()
        )
    );
}

fn join_set(values: &std::collections::BTreeSet<String>) -> String {
    if values.is_empty() {
        "none".to_owned()
    } else {
        values.iter().cloned().collect::<Vec<_>>().join(" ")
    }
}

fn doctor_line(status: &str, description: &str) {
    println!("{status:<5} {description}");
}

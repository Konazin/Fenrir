use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use tokio::sync::{mpsc, oneshot, watch, RwLock};
use tracing::{info, warn};

use crate::{
    actions::cgroup_actions::CgroupExecutor,
    app::{
        runtime_control::{RuntimeController, RuntimeEventSender},
        session_guard::{FinalizationResult, SessionGuard},
        session_manager,
    },
    cli::RuntimeCommand,
    config::{CgroupMode, Config, MemoryProtectionMode},
    domain::{
        cgroup::CgroupMemoryEvents,
        memory_protection::{
            build_memory_protection_plan, MemoryProtectionInputs, MemoryProtectionRecommendation,
        },
        policy::{PolicyEngine, PressureState},
        process::ProcessIdentity,
        runtime::{
            CollectionHealth, MembershipSnapshot, MembershipSource, MemoryEventDeltaTracker,
            MutationCommand, RuntimeBacklogMetrics, RuntimeEvent, RuntimeHealthMetrics,
            RuntimeMetricsSnapshot, RuntimeState, ShutdownReason,
        },
        session::{
            unix_seconds, GameSession, RollbackStatus, SessionLifecycle, SessionMode,
            SessionProcess,
        },
        telemetry::MetricRates,
    },
    infrastructure::{
        cgroup::{
            collect_cgroup_memory_metrics, read_cgroup_events, read_cgroup_members,
            read_cgroup_members_recursive,
        },
        cgroup_discovery::diagnose_memory_controller,
        environment::{detect_environment_profile, profile_from_capabilities},
        journal_writer::JournalWriterHandle,
        memory_low::{FsMemoryLowStore, MemoryProtectionExecutor, MemoryWriteGates},
        procfs::{ProcessCollector, ProcessError},
        session_journal::{JournalPersistence, SessionJournal},
        session_lock::SessionLock,
        system::collect_system_metrics,
    },
};

pub fn command(command: RuntimeCommand, config: &Config) -> Result<()> {
    match command {
        RuntimeCommand::Inspect => {
            println!("RUNTIME");
            println!(
                "active enabled:             {}",
                config.runtime.active_enabled
            );
            println!(
                "active run experimental:    {}",
                config.runtime.experimental.allow_active_run
            );
            println!(
                "event queue capacity:       {}",
                config.runtime.event_queue_capacity
            );
            println!(
                "mutation queue capacity:    {}",
                config.runtime.mutation_queue_capacity
            );
            println!(
                "attach max rounds:          {}",
                config.runtime.attach.max_rounds
            );
            println!(
                "membership max backlog:     {}",
                config.runtime.membership.max_backlog
            );
            let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
            let scheduler = unsafe { libc::sched_getscheduler(0) };
            let membership = std::fs::read_to_string("/proc/self/cgroup")
                .unwrap_or_else(|_| "unavailable".to_owned());
            println!("Fenrir nice:                {nice}");
            println!("Fenrir scheduler policy:    {scheduler}");
            print!("Fenrir cgroup:               {membership}");
        }
        RuntimeCommand::Doctor => {
            println!("RUNTIME DOCTOR");
            println!(
                "PASS bounded event queue ({})",
                config.runtime.event_queue_capacity
            );
            println!(
                "PASS bounded mutation queue ({})",
                config.runtime.mutation_queue_capacity
            );
            println!(
                "PASS attach rounds bounded ({})",
                config.runtime.attach.max_rounds
            );
            println!(
                "PASS process backlog bounded ({})",
                config.runtime.membership.max_backlog
            );
            if active_opted_in(config) {
                println!("PASS all active runtime gates enabled");
            } else {
                println!(
                    "WARN active runtime remains fail-closed; observe and dry-run are available"
                );
            }
            println!("PASS no memory limit, freeze, or kill mutations are implemented");
            let capabilities = session_manager::discover(config)?;
            let memory = diagnose_memory_controller(&capabilities, None);
            println!("INFO memory.current: {:?}", memory.state);
            println!("     {}", memory.reason);
            let profile = detect_environment_profile()?;
            println!("INFO Compatibility: {:?}", profile.compatibility);
            for reason in profile.reasons {
                println!("     - {reason}");
            }
        }
    }
    Ok(())
}

pub async fn run(pid: u32, once: bool, mode: CgroupMode, config: Config) -> Result<()> {
    run_with_cancel(pid, once, mode, config, None, None, true).await
}

pub(crate) async fn run_with_cancel(
    pid: u32,
    once: bool,
    mode: CgroupMode,
    config: Config,
    cancel: Option<watch::Receiver<bool>>,
    external: Option<mpsc::Receiver<ExternalRuntimeRequest>>,
    automatic_memory_low: bool,
) -> Result<()> {
    if mode == CgroupMode::Active && !active_opted_in(&config) {
        bail!("active run requires cgroup.mode='active', cgroup.enabled=true, runtime.active_enabled=true, runtime.experimental.allow_active_run=true, and cgroup.experimental.allow_process_move=true");
    }
    if mode == CgroupMode::Active {
        let profile = detect_environment_profile()?;
        if !profile.active_mode_supported {
            bail!(
                "active run requires Compatibility::Full; detected {:?}: {}",
                profile.compatibility,
                profile.reasons.join("; ")
            );
        }
    }
    if mode == CgroupMode::Observe {
        return run_observe(pid, once, config, cancel).await;
    }
    run_session_runtime(
        pid,
        once,
        mode,
        config,
        cancel,
        external,
        automatic_memory_low,
    )
    .await
}

fn active_opted_in(config: &Config) -> bool {
    config.cgroup.enabled
        && config.cgroup.mode == CgroupMode::Active
        && config.runtime.active_enabled
        && config.runtime.experimental.allow_active_run
        && config.cgroup.experimental.allow_process_move
}

async fn run_observe(
    pid: u32,
    once: bool,
    config: Config,
    mut cancel: Option<watch::Receiver<bool>>,
) -> Result<()> {
    let collector =
        ProcessCollector::new(pid).with_context(|| format!("cannot inspect PID {pid}"))?;
    let controller = RuntimeController::new();
    controller.transition(RuntimeState::Running);
    let (events, mut event_rx) =
        RuntimeEventSender::bounded(config.runtime.event_queue_capacity, controller.clone());
    let mut engine = PolicyEngine::new(config.clone());
    let started = Instant::now();
    loop {
        let system = collect_system_metrics().context("failed to collect system metrics")?;
        let process = match collector.collect() {
            Ok(process) => process,
            Err(ProcessError::Exited(_)) => {
                controller.request_shutdown(ShutdownReason::GameExited);
                break;
            }
            Err(error) => {
                controller.request_shutdown(ShutdownReason::MonitorFailure(error.to_string()));
                return Err(error.into());
            }
        };
        events.send(RuntimeEvent::MetricsUpdated);
        if let Ok(event) = event_rx.try_recv() {
            events.consumed(&event);
        }
        let decision = engine.evaluate(started.elapsed(), &system, &process);
        log_decision(
            pid,
            &decision,
            process.tree_process_count(),
            process.tree_rss_bytes,
            "process-tree",
        );
        if once {
            controller.request_shutdown(ShutdownReason::RuntimeCancelled);
            break;
        }
        let interval = adaptive_interval(&config, decision.state);
        tokio::select! {
            reason = shutdown_signal() => {
                controller.request_shutdown(reason?);
                break;
            }
            _ = wait_cancelled(&mut cancel) => {
                controller.request_shutdown(ShutdownReason::RuntimeCancelled);
                break;
            }
            _ = tokio::time::sleep(interval) => {}
        }
    }
    controller.transition(RuntimeState::Finalized);
    Ok(())
}

struct MutationRequest {
    command: MutationCommand,
    reply: oneshot::Sender<Result<(), String>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ExternalRuntimeMutation {
    ApplyMemoryLow,
    RestoreMemoryLow,
}

pub(crate) struct ExternalRuntimeRequest {
    mutation: ExternalRuntimeMutation,
    reply: oneshot::Sender<Result<String, String>>,
}

pub(crate) type ExternalRuntimeSender = mpsc::Sender<ExternalRuntimeRequest>;

pub(crate) fn external_runtime_channel(
    capacity: usize,
) -> (
    ExternalRuntimeSender,
    mpsc::Receiver<ExternalRuntimeRequest>,
) {
    mpsc::channel(capacity.clamp(1, 8))
}

pub(crate) async fn request_external_mutation(
    sender: &ExternalRuntimeSender,
    mutation: ExternalRuntimeMutation,
) -> Result<String> {
    let (reply, response) = oneshot::channel();
    sender
        .send(ExternalRuntimeRequest { mutation, reply })
        .await
        .context("managed runtime command channel closed")?;
    response
        .await
        .context("managed runtime ended before replying")?
        .map_err(anyhow::Error::msg)
}

#[derive(Debug)]
struct WorkerOutcome {
    rollback_status: Option<RollbackStatus>,
    error: Option<String>,
}

struct WorkerContext {
    session: GameSession,
    collector: ProcessCollector,
    capabilities: crate::domain::cgroup::CgroupCapabilities,
    config: Config,
    journal: JournalWriterHandle,
    _lock: SessionLock,
}

async fn run_session_runtime(
    pid: u32,
    once: bool,
    mode: CgroupMode,
    config: Config,
    mut cancel: Option<watch::Receiver<bool>>,
    external: Option<mpsc::Receiver<ExternalRuntimeRequest>>,
    automatic_memory_low: bool,
) -> Result<()> {
    let session_mode = if mode == CgroupMode::Active {
        SessionMode::Active
    } else {
        SessionMode::DryRun
    };
    let (collector, capabilities, plan) =
        session_manager::prepare_plan(pid, session_mode, &config)?;
    if mode == CgroupMode::Active && plan.session.mode != SessionMode::Active {
        bail!("active runtime requested, but no delegated writable cgroup was discovered");
    }
    let cgroup_path = plan.session.cgroup_path.clone();
    let root_identity = collector.identity().clone();
    let journal = SessionJournal::discover()?.with_retention(config.journal.retention.clone());
    let lock = SessionLock::acquire(&journal, &plan.session.id)?;
    let journal_writer = JournalWriterHandle::start(
        journal,
        &plan.session.id,
        config.runtime.journal.queue_capacity,
        Duration::from_millis(config.runtime.journal.checkpoint_timeout_ms),
    )?;
    let controller = RuntimeController::new();
    let signal_controller = controller.clone();
    let signal_task = tokio::spawn(async move {
        let signal = tokio::select! {
            result = shutdown_signal() => result,
            _ = wait_cancelled(&mut cancel) => Ok(ShutdownReason::RuntimeCancelled),
        };
        match signal {
            Ok(reason) => {
                signal_controller.request_shutdown(reason);
            }
            Err(error) => {
                signal_controller
                    .request_shutdown(ShutdownReason::InternalTaskFailure(error.to_string()));
            }
        }
    });
    let (mutation_tx, mutation_rx) = mpsc::channel(config.runtime.mutation_queue_capacity);
    let (outcome_tx, outcome_rx) = oneshot::channel();
    let session_snapshot = Arc::new(RwLock::new(plan.session.clone()));
    let worker = WorkerContext {
        session: plan.session,
        collector: collector.clone(),
        capabilities: capabilities.clone(),
        config: config.clone(),
        journal: journal_writer.clone(),
        _lock: lock,
    };
    tokio::spawn(mutation_worker(
        worker,
        mutation_rx,
        controller.clone(),
        outcome_tx,
        session_snapshot.clone(),
    ));
    let mut guard = SessionGuard::new();

    if let Err(error) = send_mutation(&mutation_tx, MutationCommand::PersistCheckpoint).await {
        controller.request_shutdown(ShutdownReason::InternalTaskFailure(error.to_string()));
        let _ = finalize_runtime(&guard, outcome_rx, &controller, &config).await;
        guard.mark_finished();
        return Err(error);
    }

    controller.transition(RuntimeState::Attaching);
    let attach_result = convergent_attach(
        &collector,
        &cgroup_path,
        &mutation_tx,
        &controller,
        &config,
        mode,
    )
    .await;
    if let Err(error) = &attach_result {
        if controller.first_shutdown_reason().is_none() {
            controller.request_shutdown(ShutdownReason::AttachFailure(error.to_string()));
        }
    } else if controller.first_shutdown_reason().is_none() {
        if let Err(error) = send_mutation(&mutation_tx, MutationCommand::MarkRunning).await {
            controller.request_shutdown(ShutdownReason::InternalTaskFailure(error.to_string()));
        }
        controller.transition(RuntimeState::Running);
    }

    let runtime_result = if controller.first_shutdown_reason().is_some() {
        Ok(())
    } else if attach_result.is_ok() {
        collect_runtime(
            pid,
            once,
            mode,
            &config,
            &collector,
            &cgroup_path,
            &controller,
            mutation_tx.clone(),
            root_identity,
            session_snapshot.clone(),
            journal_writer,
            external,
            automatic_memory_low,
        )
        .await
    } else {
        attach_result
    };
    if controller.first_shutdown_reason().is_none() {
        let reason = runtime_result
            .as_ref()
            .err()
            .map(|error| ShutdownReason::MonitorFailure(error.to_string()))
            .unwrap_or(ShutdownReason::RuntimeCancelled);
        controller.request_shutdown(reason);
    }
    info!(reason = ?controller.first_shutdown_reason(), "runtime entering centralized finalization");
    drop(mutation_tx);
    let finalization = finalize_runtime(&guard, outcome_rx, &controller, &config).await;
    signal_task.abort();
    guard.mark_finished();
    runtime_result?;
    finalization
}

async fn finalize_runtime(
    guard: &SessionGuard,
    outcome_rx: oneshot::Receiver<WorkerOutcome>,
    controller: &RuntimeController,
    config: &Config,
) -> Result<()> {
    let timeout = Duration::from_secs(config.runtime.shutdown_timeout_seconds);
    let attempt = guard
        .finalizer()
        .finalize(|| async move {
            match tokio::time::timeout(timeout, outcome_rx).await {
                Ok(Ok(outcome)) if outcome.error.is_none() => FinalizationResult {
                    rollback_status: outcome.rollback_status,
                    error: None,
                },
                Ok(Ok(outcome)) => FinalizationResult::failed(
                    outcome
                        .error
                        .unwrap_or_else(|| "mutation worker failed".to_owned()),
                ),
                Ok(Err(_)) => {
                    FinalizationResult::failed("mutation worker exited without final outcome")
                }
                Err(_) => {
                    FinalizationResult::failed("runtime shutdown timed out; journal was preserved")
                }
            }
        })
        .await;
    let result = match attempt {
        crate::app::session_guard::FinalizationAttempt::Executed(result)
        | crate::app::session_guard::FinalizationAttempt::Joined(result)
        | crate::app::session_guard::FinalizationAttempt::AlreadyFinished(result) => result,
    };
    if let Some(error) = result.error {
        controller.transition(RuntimeState::Failed);
        bail!(error);
    }
    controller.transition(RuntimeState::Finalized);
    Ok(())
}

async fn mutation_worker(
    context: WorkerContext,
    mut requests: mpsc::Receiver<MutationRequest>,
    controller: RuntimeController,
    outcome: oneshot::Sender<WorkerOutcome>,
    snapshot: Arc<RwLock<GameSession>>,
) {
    let context = Arc::new(Mutex::new(context));
    let mut shutdown = controller.subscribe_shutdown();
    let mut failure = None;
    loop {
        if shutdown.borrow().is_some() {
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_ok() && shutdown.borrow().is_some() { break; }
            }
            request = requests.recv() => {
                let Some(request) = request else {
                    if controller.first_shutdown_reason().is_none() {
                        controller.request_shutdown(ShutdownReason::InternalTaskFailure("mutation command channel closed".to_owned()));
                    }
                    break;
                };
                let blocking_context = context.clone();
                let blocking_controller = controller.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let mut context = blocking_context
                        .lock()
                        .map_err(|_| "mutation context mutex was poisoned".to_owned())?;
                    execute_mutation(&mut context, &blocking_controller, request.command)
                        .map_err(|error| error.to_string())?;
                    Ok::<_, String>(context.session.clone())
                })
                .await
                .map_err(|error| format!("blocking mutation task failed: {error}"))
                .and_then(|result| result);
                let reply_result = match result {
                    Ok(session) => {
                        *snapshot.write().await = session;
                        Ok(())
                    }
                    Err(error) => Err(error),
                };
                let _ = request.reply.send(reply_result.clone());
                if let Err(error) = reply_result {
                    failure = Some(error.clone());
                    controller.request_shutdown(ShutdownReason::InternalTaskFailure(error));
                }
            }
        }
    }
    requests.close();
    while let Ok(request) = requests.try_recv() {
        let _ = request.reply.send(Err(
            "runtime is finalizing; mutation was cancelled".to_owned()
        ));
    }
    let blocking_context = context.clone();
    let final_result = tokio::task::spawn_blocking(move || {
        let mut context = blocking_context
            .lock()
            .map_err(|_| "mutation context mutex was poisoned".to_owned())?;
        let rollback = {
            let WorkerContext {
                session,
                collector,
                capabilities,
                config,
                journal,
                _lock: _,
            } = &mut *context;
            let restore_error = if config.memory_protection.restore_on_exit
                && session.memory_protection.original_low_bytes.is_some()
            {
                let profile = profile_from_capabilities(capabilities);
                let memory = MemoryProtectionExecutor::new(
                    &config.memory_protection,
                    journal,
                    &FsMemoryLowStore,
                );
                memory
                    .restore(
                        session,
                        MemoryWriteGates {
                            compatibility: profile.compatibility,
                            runtime_active: active_opted_in(config),
                            session_lock_held: true,
                            telemetry_healthy: true,
                            session_cgroup_validated: true,
                        },
                        || false,
                    )
                    .err()
            } else {
                None
            };
            if let Some(error) = restore_error {
                session.rollback_errors.push(error.to_string());
                session.rollback_status = RollbackStatus::Partial;
                let _ = session.transition(SessionLifecycle::Failed);
                let _ = journal.persist(session);
                Err(anyhow::anyhow!(
                    "memory.low restore failed before cgroup rollback: {error}"
                ))
            } else {
                let executor =
                    CgroupExecutor::with_journal(capabilities, &config.cgroup, collector, journal)
                        .with_cleanup_retries(
                            config.runtime.cleanup.remove_retry_count,
                            config.runtime.cleanup.remove_retry_delay_ms,
                        );
                executor.rollback(session)
            }
        };
        let (status, rollback_error) = match rollback {
            Ok(status) => (Some(status), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let mut persistence_error = context
            .journal
            .persist(&context.session)
            .err()
            .map(|error| error.to_string());
        if let Err(error) = context.journal.shutdown() {
            persistence_error.get_or_insert_with(|| error.to_string());
        }
        Ok::<_, String>((
            status,
            rollback_error.or(persistence_error),
            context.session.clone(),
        ))
    })
    .await
    .map_err(|error| format!("blocking rollback task failed: {error}"))
    .and_then(|result| result);
    let (status, rollback_error, final_session) = match final_result {
        Ok(result) => result,
        Err(error) => (None, Some(error), snapshot.read().await.clone()),
    };
    *snapshot.write().await = final_session;
    let _ = outcome.send(WorkerOutcome {
        rollback_status: status,
        error: failure.or(rollback_error),
    });
}

fn execute_mutation(
    context: &mut WorkerContext,
    controller: &RuntimeController,
    command: MutationCommand,
) -> Result<()> {
    match command {
        MutationCommand::AttachProcesses(identities) => {
            if !controller.accepts_mutations() {
                bail!("attach refused after Finalizing");
            }
            let added = add_new_processes(context, identities)?;
            let already_prepared = context.session.lifecycle != SessionLifecycle::Prepared;
            let cgroup_ready =
                context.session.mode != SessionMode::Active || context.session.cgroup_path.exists();
            if added == 0 && already_prepared && cgroup_ready {
                return Ok(());
            }
            if context.session.mode != SessionMode::Active {
                if context.session.lifecycle == SessionLifecycle::Prepared {
                    context.session.transition(SessionLifecycle::Attached)?;
                }
                context.journal.persist(&context.session)?;
                return Ok(());
            }
            let executor = CgroupExecutor::with_journal(
                &context.capabilities,
                &context.config.cgroup,
                &context.collector,
                &context.journal,
            );
            if context.session.mode == SessionMode::Active && !context.session.cgroup_path.exists()
            {
                executor.create(&mut context.session)?;
            }
            executor.attach(&mut context.session)
        }
        MutationCommand::PersistCheckpoint => {
            context.journal.persist(&context.session)?;
            Ok(())
        }
        MutationCommand::BeginRollback(reason) => {
            controller.request_shutdown(reason);
            Ok(())
        }
        MutationCommand::RemoveSessionCgroup => {
            bail!("cgroup removal is part of centralized rollback")
        }
        MutationCommand::MarkRunning => {
            if context.session.lifecycle == SessionLifecycle::Attached
                || context.session.lifecycle == SessionLifecycle::Prepared
            {
                context.session.transition(SessionLifecycle::Running)?;
                context.journal.persist(&context.session)?;
            }
            Ok(())
        }
        MutationCommand::ApplyMemoryProtection(inputs) => {
            if !controller.accepts_mutations() {
                bail!("memory.low adjustment refused after Finalizing");
            }
            let profile = profile_from_capabilities(&context.capabilities);
            let executor = MemoryProtectionExecutor::new(
                &context.config.memory_protection,
                &context.journal,
                &FsMemoryLowStore,
            );
            executor.apply(
                &mut context.session,
                &inputs,
                MemoryWriteGates {
                    compatibility: profile.compatibility,
                    runtime_active: active_opted_in(&context.config),
                    session_lock_held: true,
                    telemetry_healthy: inputs.telemetry_healthy,
                    session_cgroup_validated: true,
                },
                || !controller.accepts_mutations(),
            )?;
            Ok(())
        }
        MutationCommand::RestoreMemoryProtection => {
            let profile = profile_from_capabilities(&context.capabilities);
            let executor = MemoryProtectionExecutor::new(
                &context.config.memory_protection,
                &context.journal,
                &FsMemoryLowStore,
            );
            executor.restore(
                &mut context.session,
                MemoryWriteGates {
                    compatibility: profile.compatibility,
                    runtime_active: active_opted_in(&context.config),
                    session_lock_held: true,
                    telemetry_healthy: true,
                    session_cgroup_validated: true,
                },
                || false,
            )?;
            Ok(())
        }
    }
}

fn add_new_processes(
    context: &mut WorkerContext,
    identities: Vec<ProcessIdentity>,
) -> Result<usize> {
    let mut added = 0;
    for identity in identities {
        if context.session.known_processes.iter().any(|known| {
            known.pid == identity.pid && known.start_time_ticks == identity.start_time_ticks
        }) {
            continue;
        }
        let details = match context.collector.details(identity.pid) {
            Ok(details) => details,
            Err(ProcessError::Exited(_)) => continue,
            Err(error) => return Err(error.into()),
        };
        if details.identity.start_time_ticks != identity.start_time_ticks
            || details.uid != identity.uid
        {
            bail!(
                "PID {} identity changed before it reached the mutation worker",
                identity.pid
            );
        }
        let root = context
            .capabilities
            .mount_root
            .as_deref()
            .context("missing cgroup mount root")?;
        let mount = context
            .capabilities
            .mount_point
            .as_deref()
            .context("missing cgroup mount point")?;
        let suffix = details
            .cgroup
            .strip_prefix(root)
            .context("process membership escaped cgroup root")?;
        let current_cgroup = mount.join(suffix);
        let original_cgroup = if current_cgroup.starts_with(&context.session.cgroup_path) {
            context
                .session
                .known_processes
                .iter()
                .find(|process| process.pid == context.session.initial_pid)
                .map(|process| process.original_cgroup.clone())
                .context("initial process has no recorded original cgroup")?
        } else {
            current_cgroup
        };
        context.session.known_processes.push(SessionProcess {
            pid: identity.pid,
            start_time_ticks: identity.start_time_ticks,
            uid: identity.uid,
            command: details.command,
            original_cgroup,
            approved_for_move: true,
            moved: false,
            moved_unix_seconds: None,
        });
        added += 1;
    }
    Ok(added)
}

async fn send_mutation(
    sender: &mpsc::Sender<MutationRequest>,
    command: MutationCommand,
) -> Result<()> {
    let (reply, response) = oneshot::channel();
    sender
        .send(MutationRequest { command, reply })
        .await
        .context("mutation worker stopped")?;
    response
        .await
        .context("mutation worker dropped response")?
        .map_err(anyhow::Error::msg)
}

async fn convergent_attach(
    collector: &ProcessCollector,
    cgroup_path: &Path,
    mutations: &mpsc::Sender<MutationRequest>,
    controller: &RuntimeController,
    config: &Config,
    mode: CgroupMode,
) -> Result<()> {
    let mut seen = HashSet::new();
    for round in 0..config.runtime.attach.max_rounds {
        if !controller.accepts_mutations() {
            return Ok(());
        }
        let process = collector
            .collect()
            .context("root process exited during convergent attach")?;
        let details = collector.tree_details(&process)?;
        if details.len() >= config.runtime.membership.max_backlog {
            bail!(
                "RescanRequired: process backlog reached the configured limit of {}",
                config.runtime.membership.max_backlog
            );
        }
        let mut identities = details
            .into_iter()
            .map(|details| details.identity)
            .filter(|identity| seen.insert(identity.clone()))
            .take(config.runtime.attach.max_processes_per_round)
            .collect::<Vec<_>>();
        identities.sort_by_key(|identity| (identity.pid != collector.identity().pid, identity.pid));
        if !identities.is_empty() {
            send_mutation(mutations, MutationCommand::AttachProcesses(identities)).await?;
        }
        if mode == CgroupMode::DryRun {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(config.runtime.attach.settle_delay_ms)).await;
        if !controller.accepts_mutations() {
            return Ok(());
        }
        let refreshed = collector.collect()?;
        let current = collector.tree_details(&refreshed)?;
        let members = match read_cgroup_members_recursive(cgroup_path) {
            Ok(members) => members,
            Err(_) if controller.first_shutdown_reason().is_some() => return Ok(()),
            Err(error) => return Err(error),
        }
        .into_iter()
        .collect::<HashSet<_>>();
        let all_attached = current
            .iter()
            .all(|details| members.contains(&details.identity.pid));
        let all_seen = current
            .iter()
            .all(|details| seen.contains(&details.identity));
        if all_attached && all_seen {
            return Ok(());
        }
        if round + 1 == config.runtime.attach.max_rounds {
            bail!(
                "attach did not converge after {} bounded rounds",
                config.runtime.attach.max_rounds
            );
        }
    }
    bail!("attach stopped without convergence")
}

#[allow(clippy::too_many_arguments)]
async fn collect_runtime(
    pid: u32,
    once: bool,
    mode: CgroupMode,
    config: &Config,
    collector: &ProcessCollector,
    cgroup_path: &Path,
    controller: &RuntimeController,
    mutation_tx: mpsc::Sender<MutationRequest>,
    root_identity: ProcessIdentity,
    session_snapshot: Arc<RwLock<GameSession>>,
    journal: JournalWriterHandle,
    mut external: Option<mpsc::Receiver<ExternalRuntimeRequest>>,
    automatic_memory_low: bool,
) -> Result<()> {
    let (events, mut event_rx) =
        RuntimeEventSender::bounded(config.runtime.event_queue_capacity, controller.clone());
    let mut engine = PolicyEngine::new(config.clone());
    let mut deltas = MemoryEventDeltaTracker::default();
    let started = Instant::now();
    let mut health = RuntimeHealthMetrics::default();
    let mut consecutive_cgroup_failures = 0_u64;
    let mut shutdown = controller.subscribe_shutdown();
    let mut last_full_rescan = Instant::now()
        .checked_sub(Duration::from_secs(
            config.runtime.membership.full_rescan_interval_seconds,
        ))
        .unwrap_or_else(Instant::now);
    let mut memory_recovery_started: Option<Instant> = None;
    loop {
        let scan_started = Instant::now();
        let system = collect_system_metrics()?;
        let process = match collector.collect() {
            Ok(process) => process,
            Err(ProcessError::Exited(_)) => {
                controller.request_shutdown(ShutdownReason::GameExited);
                break;
            }
            Err(error) => {
                health.collection_failures = health.collection_failures.saturating_add(1);
                warn!(collection_failures = health.collection_failures, %error, "runtime collector failed");
                controller.request_shutdown(ShutdownReason::MonitorFailure(error.to_string()));
                break;
            }
        };
        let mut collection_error = None;
        let cgroup = if mode == CgroupMode::Active {
            match collect_cgroup_memory_metrics(cgroup_path) {
                Ok(metrics) => {
                    consecutive_cgroup_failures = 0;
                    Some(metrics)
                }
                Err(error) => {
                    health.collection_failures = health.collection_failures.saturating_add(1);
                    consecutive_cgroup_failures = consecutive_cgroup_failures.saturating_add(1);
                    collection_error = Some(error.to_string());
                    if consecutive_cgroup_failures.is_power_of_two() {
                        warn!(failures = consecutive_cgroup_failures, %error, "cgroup memory metrics unavailable; continuing with system metrics and cgroup membership");
                    }
                    None
                }
            }
        } else {
            None
        };
        let (membership, rescan_required) = if mode == CgroupMode::Active {
            let full_rescan_due = last_full_rescan.elapsed()
                >= Duration::from_secs(config.runtime.membership.full_rescan_interval_seconds);
            let pids = if full_rescan_due {
                last_full_rescan = Instant::now();
                read_cgroup_members_recursive(cgroup_path)?
            } else {
                read_cgroup_members(cgroup_path)?
            };
            let backlog_exceeded = pids.len() > config.runtime.membership.max_backlog;
            let truncated =
                backlog_exceeded || pids.len() > config.runtime.membership.max_processes_per_cycle;
            let cycle_budget =
                Duration::from_millis(config.runtime.membership.max_cycle_duration_ms);
            let identities = pids
                .into_iter()
                .take(config.runtime.membership.max_processes_per_cycle)
                .take_while(|_| {
                    scan_started.elapsed() < cycle_budget && controller.accepts_mutations()
                })
                .filter_map(|member| {
                    collector
                        .details(member)
                        .ok()
                        .map(|details| details.identity)
                })
                .collect::<Vec<_>>();
            let budget_exhausted = scan_started.elapsed() >= cycle_budget;
            (
                MembershipSnapshot {
                    source: MembershipSource::Cgroup,
                    processes: identities,
                    truncated: truncated || budget_exhausted,
                },
                truncated || budget_exhausted,
            )
        } else {
            let identities = collector
                .tree_details(&process)?
                .into_iter()
                .map(|details| details.identity)
                .collect();
            (
                MembershipSnapshot {
                    source: MembershipSource::ProcessTree,
                    processes: identities,
                    truncated: false,
                },
                false,
            )
        };
        if mode == CgroupMode::Active && controller.accepts_mutations() {
            let tree = collector.tree_details(&process)?;
            if tree.len() >= config.runtime.membership.max_backlog {
                events.send(RuntimeEvent::RescanRequired);
            } else {
                let current_members = membership
                    .processes
                    .iter()
                    .map(|identity| (identity.pid, identity.start_time_ticks, identity.uid))
                    .collect::<HashSet<_>>();
                let known = session_snapshot
                    .read()
                    .await
                    .known_processes
                    .iter()
                    .map(|process| (process.pid, process.start_time_ticks, process.uid))
                    .collect::<HashSet<_>>();
                let mut newcomers = membership
                    .processes
                    .iter()
                    .filter(|identity| {
                        !known.contains(&(identity.pid, identity.start_time_ticks, identity.uid))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                newcomers.extend(tree.into_iter().map(|details| details.identity).filter(
                    |identity| {
                        !current_members.contains(&(
                            identity.pid,
                            identity.start_time_ticks,
                            identity.uid,
                        )) && !known.contains(&(
                            identity.pid,
                            identity.start_time_ticks,
                            identity.uid,
                        ))
                    },
                ));
                newcomers.sort_by_key(|identity| {
                    (identity.pid, identity.start_time_ticks, identity.uid)
                });
                newcomers.dedup();
                newcomers.truncate(config.runtime.membership.max_processes_per_cycle);
                if !newcomers.is_empty() {
                    match send_mutation(&mutation_tx, MutationCommand::AttachProcesses(newcomers))
                        .await
                    {
                        Ok(()) => {
                            events.send(RuntimeEvent::MembershipChanged);
                        }
                        Err(_) if controller.first_shutdown_reason().is_some() => break,
                        Err(error) => return Err(error.context("continuous attach failed")),
                    }
                }
            }
        }
        if mode == CgroupMode::Active && !read_cgroup_events(cgroup_path)?.populated {
            controller.request_shutdown(ShutdownReason::CgroupEmpty);
        }
        let event_deltas = cgroup
            .as_ref()
            .map(|metrics| {
                deltas.update(CgroupMemoryEvents {
                    high: metrics.high_events,
                    max: metrics.max_events,
                    oom: metrics.oom_events,
                    oom_kill: metrics.oom_kill_events,
                    oom_group_kill: metrics
                        .events_local
                        .as_ref()
                        .map(|events| events.oom_group_kill)
                        .unwrap_or_default(),
                    ..CgroupMemoryEvents::default()
                })
            })
            .unwrap_or_default();
        health.scan_duration_ms =
            scan_started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        health.active_process_count = membership.processes.len();
        health.event_queue_len = events.queue_len();
        health.mutation_queue_len = mutation_tx.max_capacity() - mutation_tx.capacity();
        health.dropped_or_coalesced_events = events.coalesced_count();
        health.journal = journal.health();
        health.journal_write_duration_ms = health.journal.write_duration_ms;
        let snapshot = RuntimeMetricsSnapshot {
            system,
            cgroup,
            membership,
            event_deltas,
            backlog: RuntimeBacklogMetrics {
                pending_events: health.event_queue_len,
                pending_mutations: health.mutation_queue_len,
                coalesced_events: health.dropped_or_coalesced_events,
                rescan_required,
            },
            runtime_health: health.clone(),
            collection_health: CollectionHealth {
                healthy: collection_error.is_none(),
                consecutive_failures: consecutive_cgroup_failures,
                last_error: collection_error,
            },
        };
        events.send(RuntimeEvent::MetricsUpdated);
        if rescan_required {
            events.send(RuntimeEvent::RescanRequired);
        }
        while let Ok(event) = event_rx.try_recv() {
            events.consumed(&event);
        }
        let decision = if mode == CgroupMode::Active {
            engine.evaluate_runtime(started.elapsed(), &snapshot, &root_identity)
        } else {
            engine.evaluate(started.elapsed(), &snapshot.system, &process)
        };
        let rss = snapshot
            .cgroup
            .as_ref()
            .map(|metrics| metrics.current_bytes)
            .unwrap_or(process.tree_rss_bytes);
        log_decision(
            pid,
            &decision,
            snapshot.membership.processes.len(),
            rss,
            if mode == CgroupMode::Active {
                "cgroup"
            } else {
                "process-tree"
            },
        );
        if decision.state == PressureState::Recovering {
            memory_recovery_started.get_or_insert_with(Instant::now);
        } else {
            memory_recovery_started = None;
        }
        let mut latest_memory_inputs = None;
        if mode == CgroupMode::Active && config.memory_protection.enabled {
            let session_view = session_snapshot.read().await.clone();
            if let Some(inputs) = runtime_memory_inputs(
                config,
                &snapshot,
                &decision,
                &session_view,
                memory_recovery_started,
            ) {
                let (plan, recommendation) =
                    build_memory_protection_plan(&config.memory_protection, &inputs);
                info!(
                    state = ?inputs.state,
                    current_low = plan.current_low_bytes,
                    suggested_low = plan.suggested_low_bytes,
                    maximum_low = plan.maximum_allowed_bytes,
                    applicable = plan.applicable,
                    recommendation = ?recommendation,
                    reason = %plan.reason,
                    mode = ?config.memory_protection.mode,
                    "memory.low protection plan"
                );
                latest_memory_inputs = Some(inputs.clone());
                match config.memory_protection.mode {
                    MemoryProtectionMode::Disabled | MemoryProtectionMode::Simulate => {}
                    MemoryProtectionMode::Active
                        if automatic_memory_low
                            && plan.applicable
                            && matches!(
                                recommendation,
                                MemoryProtectionRecommendation::IncreaseLow { .. }
                            ) =>
                    {
                        send_mutation(&mutation_tx, MutationCommand::ApplyMemoryProtection(inputs))
                            .await?;
                    }
                    MemoryProtectionMode::Active
                        if automatic_memory_low
                            && session_view.memory_protection.applied_low_bytes.is_some()
                            && config.memory_protection.restore_on_recovery
                            && (decision.state == PressureState::Normal
                                || (decision.state == PressureState::Recovering
                                    && inputs.recovery_stable)) =>
                    {
                        send_mutation(&mutation_tx, MutationCommand::RestoreMemoryProtection)
                            .await?;
                    }
                    MemoryProtectionMode::Active => {}
                }
            }
        }
        if controller.first_shutdown_reason().is_some() {
            break;
        }
        if once {
            controller.request_shutdown(ShutdownReason::RuntimeCancelled);
            break;
        }
        let interval = adaptive_interval(config, decision.state);
        tokio::select! {
            biased;
            _ = shutdown.changed() => { break; }
            request = receive_external(&mut external) => {
                handle_external_runtime_request(
                    request,
                    mode,
                    latest_memory_inputs.as_ref(),
                    &mutation_tx,
                    &session_snapshot,
                    config,
                ).await;
            }
            _ = tokio::time::sleep(interval) => {}
        }
    }
    Ok(())
}

async fn receive_external(
    receiver: &mut Option<mpsc::Receiver<ExternalRuntimeRequest>>,
) -> ExternalRuntimeRequest {
    if let Some(channel) = receiver {
        if let Some(request) = channel.recv().await {
            return request;
        }
        *receiver = None;
    }
    std::future::pending().await
}

async fn handle_external_runtime_request(
    request: ExternalRuntimeRequest,
    mode: CgroupMode,
    inputs: Option<&MemoryProtectionInputs>,
    mutation_tx: &mpsc::Sender<MutationRequest>,
    session_snapshot: &Arc<RwLock<GameSession>>,
    config: &Config,
) {
    let result = async {
        if mode != CgroupMode::Active {
            bail!("memory.low mutations require an Active managed runtime");
        }
        if config.memory_protection.mode != MemoryProtectionMode::Active {
            bail!("memory.low mutations require memory_protection.mode='active'");
        }
        match request.mutation {
            ExternalRuntimeMutation::ApplyMemoryLow => {
                let inputs = inputs.context("no healthy memory.low plan is available yet")?;
                let (plan, recommendation) =
                    build_memory_protection_plan(&config.memory_protection, inputs);
                if !plan.applicable
                    || !matches!(
                        recommendation,
                        MemoryProtectionRecommendation::IncreaseLow { .. }
                    )
                {
                    bail!(
                        "current backend plan refuses memory.low apply: {}",
                        plan.reason
                    );
                }
                send_mutation(
                    mutation_tx,
                    MutationCommand::ApplyMemoryProtection(inputs.clone()),
                )
                .await?;
                let verified = session_snapshot
                    .read()
                    .await
                    .memory_protection
                    .applied_low_bytes
                    .context("memory.low apply completed without a verified journal value")?;
                Ok(format!("applied-and-verified:{verified}"))
            }
            ExternalRuntimeMutation::RestoreMemoryLow => {
                send_mutation(mutation_tx, MutationCommand::RestoreMemoryProtection).await?;
                Ok("restored-and-verified".to_owned())
            }
        }
    }
    .await
    .map_err(|error: anyhow::Error| error.to_string());
    let _ = request.reply.send(result);
}

fn runtime_memory_inputs(
    config: &Config,
    snapshot: &RuntimeMetricsSnapshot,
    decision: &crate::domain::policy::PolicyDecision,
    session: &GameSession,
    recovery_started: Option<Instant>,
) -> Option<MemoryProtectionInputs> {
    let cgroup = snapshot.cgroup.as_ref()?;
    let current_low = cgroup.low_bytes?;
    let used = snapshot
        .system
        .memory
        .total_bytes
        .saturating_sub(snapshot.system.memory.available_bytes);
    let outside = used.saturating_sub(cgroup.current_bytes);
    let telemetry_healthy = snapshot.collection_health.healthy
        && snapshot.system.pressure.is_some()
        && cgroup.pressure.is_some()
        && cgroup.stat.pgmajfault.is_some();
    let seconds_since_adjustment = session
        .memory_protection
        .last_adjustment_unix_seconds
        .map(|at| unix_seconds().saturating_sub(at));
    Some(MemoryProtectionInputs {
        total_ram_bytes: snapshot.system.memory.total_bytes,
        mem_available_bytes: snapshot.system.memory.available_bytes,
        swap_total_bytes: snapshot.system.memory.swap_total_bytes,
        swap_used_bytes: snapshot.system.memory.swap_used_bytes,
        current_low_bytes: current_low,
        original_low_bytes: session
            .memory_protection
            .original_low_bytes
            .unwrap_or(current_low),
        game_current_bytes: cgroup.current_bytes,
        memory_outside_cgroup_bytes: outside,
        global_psi_some_avg10: snapshot
            .system
            .pressure
            .as_ref()
            .map(|pressure| pressure.some.avg10),
        cgroup_psi_some_avg10: cgroup.pressure.as_ref().map(|pressure| pressure.some.avg10),
        rates: MetricRates {
            memory_growth_bytes_per_second: decision.signals.rates.memory_growth_bytes_per_second,
            available_memory_change_per_second: decision
                .signals
                .rates
                .available_memory_change_per_second,
            swap_growth_bytes_per_second: decision.signals.rates.swap_growth_bytes_per_second,
            major_faults_per_second: decision.signals.rates.major_faults_per_second,
        },
        integrated_gpu: false,
        state: decision.state,
        telemetry_healthy,
        seconds_since_adjustment,
        recovery_stable: recovery_started.is_some_and(|started| {
            started.elapsed()
                >= Duration::from_secs(config.memory_protection.recovery_stability_seconds)
        }),
    })
}

fn adaptive_interval(config: &Config, state: PressureState) -> Duration {
    let millis = if state == PressureState::Normal {
        config.runtime.membership.normal_scan_interval_ms
    } else {
        config.runtime.membership.pressure_scan_interval_ms
    };
    Duration::from_millis(millis)
}

fn log_decision(
    pid: u32,
    decision: &crate::domain::policy::PolicyDecision,
    count: usize,
    rss: u64,
    source: &str,
) {
    info!(pid, state=?decision.state, previous_state=?decision.previous_state, membership_source=source,
        active_process_count=count, game_rss_mib=rss as f64 / 1_048_576.0,
        reasons=?decision.reasons, recommendations=?decision.recommendations,
        "runtime policy sample");
    if decision.state != decision.previous_state {
        warn!(from=?decision.previous_state, to=?decision.state, "runtime policy state changed");
    }
}

async fn shutdown_signal() -> Result<ShutdownReason> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut interrupt =
            signal(SignalKind::interrupt()).context("failed to install SIGINT handler")?;
        let mut terminate =
            signal(SignalKind::terminate()).context("failed to install SIGTERM handler")?;
        tokio::select! {
            _ = interrupt.recv() => Ok(ShutdownReason::SigInt),
            _ = terminate.recv() => Ok(ShutdownReason::SigTerm),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c()
            .await
            .context("failed to install interrupt handler")?;
        Ok(ShutdownReason::SigInt)
    }
}

async fn wait_cancelled(cancel: &mut Option<watch::Receiver<bool>>) {
    match cancel {
        Some(receiver) => {
            if *receiver.borrow() {
                return;
            }
            while receiver.changed().await.is_ok() {
                if *receiver.borrow() {
                    return;
                }
            }
        }
        None => std::future::pending::<()>().await,
    }
}

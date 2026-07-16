use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tokio::{net::UnixListener, sync::watch, task::JoinSet};

use crate::{
    app::{memory, runtime},
    config::{CgroupMode, Config, MemoryProtectionMode},
    domain::ipc::{
        ActiveOptInsDto, DiagnosticExportDto, DoctorCheckDto, DoctorDto, EventDto, IpcRequest,
        MemoryPlanDto, ProcessDto, ProcessSnapshotDto, RequestEnvelope, ResponseEnvelope,
        RuntimeStatusDto, SessionDto, SessionListItemDto, SessionPreset, SnapshotDto, IPC_VERSION,
    },
    domain::{
        policy::PolicyEngine,
        profile::{detect_sober, machine_recommendation, ProfileProcessCandidate},
        session::{GameSession, MemoryLowRestoreStatus, SessionMode},
        session_report::{
            GameSessionReport, MemoryLowChange, PolicyTransition, RollbackResult, RuntimeOverhead,
            SESSION_REPORT_FORMAT,
        },
    },
    infrastructure::{
        cgroup::collect_cgroup_memory_metrics,
        environment::detect_environment_profile,
        ipc as transport,
        procfs::{list_current_user_processes, ProcessCollector},
        session_journal::SessionJournal,
        session_report::SessionReportStore,
        system::{collect_system_metrics, doctor_checks, CheckStatus},
    },
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_EVENTS: usize = 200;
const MAX_CONNECTIONS: usize = 16;

#[derive(Clone)]
struct Daemon {
    config: Config,
    socket: PathBuf,
    state: Arc<Mutex<DaemonState>>,
    limiter: Arc<Mutex<RateLimiter>>,
}

#[derive(Default)]
struct DaemonState {
    runtime: Option<ManagedRuntime>,
    generation: u64,
    last_error: Option<String>,
    events: VecDeque<EventDto>,
    overhead_previous: Option<(Instant, u64)>,
    report: Option<ReportAccumulator>,
}

struct ReportAccumulator {
    id: String,
    session_id: Option<String>,
    started_at: u64,
    started: Instant,
    process_name: String,
    profile_id: Option<String>,
    mode: SessionMode,
    peak_game_memory_bytes: u64,
    minimum_available_memory_bytes: u64,
    peak_swap_bytes: u64,
    peak_global_psi: Option<f64>,
    peak_cgroup_psi: Option<f64>,
    oom_events: u64,
    oom_kill_events: u64,
    memory_low_changes: Vec<MemoryLowChange>,
    last_memory_low: Option<u64>,
    policy_transitions: Vec<PolicyTransition>,
    latest_policy_state: Option<String>,
    latest_policy_reasons: Vec<String>,
    policy: PolicyEngine,
    cpu_total: f64,
    peak_cpu: f64,
    initial_rss: u64,
    final_rss: u64,
    peak_rss: u64,
    initial_fds: usize,
    final_fds: usize,
    peak_fds: usize,
    peak_event_queue_len: usize,
    samples: u64,
    overhead_previous: Option<(Instant, u64)>,
}

struct ManagedRuntime {
    pid: u32,
    mode: CgroupMode,
    preset: SessionPreset,
    started_unix_seconds: u64,
    cancel: watch::Sender<bool>,
    external: Option<runtime::ExternalRuntimeSender>,
}

#[derive(Default)]
struct RateLimiter {
    requests: VecDeque<Instant>,
    last_mutation: Option<Instant>,
}

pub async fn serve(config: Config) -> Result<()> {
    let path = transport::socket_path()?;
    serve_at(path, config).await
}

async fn serve_at(path: PathBuf, config: Config) -> Result<()> {
    transport::remove_stale_socket(&path)?;
    let listener = UnixListener::bind(&path)
        .with_context(|| format!("cannot bind private IPC socket {}", path.display()))?;
    transport::secure_socket_file(&path)?;
    let daemon = Daemon {
        config,
        socket: path.clone(),
        state: Arc::new(Mutex::new(DaemonState::default())),
        limiter: Arc::new(Mutex::new(RateLimiter::default())),
    };
    daemon.event("info", "daemon", "private IPC daemon started");
    let mut tasks = JoinSet::new();
    let mut signal = Box::pin(shutdown_signal());
    loop {
        tokio::select! {
            result = listener.accept(), if tasks.len() < MAX_CONNECTIONS => {
                let (stream, _) = result.context("IPC accept failed")?;
                let daemon = daemon.clone();
                tasks.spawn(async move {
                    if let Err(error) = daemon.handle_connection(stream).await {
                        daemon.event("warn", "ipc", &format!("request rejected: {error}"));
                    }
                });
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {}
            result = &mut signal => {
                result?;
                daemon.stop_runtime();
                break;
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while daemon.runtime_status().running && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(listener);
    let _ = fs::remove_file(&path);
    Ok(())
}

impl Daemon {
    async fn handle_connection(&self, mut stream: tokio::net::UnixStream) -> Result<()> {
        let peer = stream
            .peer_cred()
            .context("cannot inspect IPC peer credentials")?;
        transport::authorize_peer_uid(unsafe { libc::geteuid() }, peer.uid())?;
        let result =
            tokio::time::timeout(REQUEST_TIMEOUT, transport::read_frame(&mut stream)).await;
        let response = match result {
            Err(_) => ResponseEnvelope::failure(0, "timeout", "IPC request timed out", true),
            Ok(Err(error)) => {
                ResponseEnvelope::failure(0, "invalid-frame", error.to_string(), false)
            }
            Ok(Ok(payload)) => match serde_json::from_slice::<RequestEnvelope>(&payload) {
                Err(error) => {
                    ResponseEnvelope::failure(0, "invalid-request", error.to_string(), false)
                }
                Ok(request) if request.version != IPC_VERSION => ResponseEnvelope::failure(
                    request.id,
                    "version-mismatch",
                    format!("expected {IPC_VERSION}"),
                    false,
                ),
                Ok(request) => self.dispatch(request).await,
            },
        };
        let payload = serde_json::to_vec(&response)?;
        transport::write_frame(&mut stream, &payload).await
    }

    async fn dispatch(&self, envelope: RequestEnvelope) -> ResponseEnvelope {
        let id = envelope.id;
        if let Err(message) = self.check_rate_limit(envelope.request.is_mutating()) {
            return ResponseEnvelope::failure(id, "rate-limited", message, true);
        }
        let result = match envelope.request {
            IpcRequest::GetStatus {} => self.get_status().map(to_value),
            IpcRequest::GetSnapshot {} => self.get_snapshot().map(to_value),
            IpcRequest::ListProcesses {} => self.list_processes().map(to_value),
            IpcRequest::InspectProcess { pid } => self.inspect_process(pid).map(to_value),
            IpcRequest::ListSessions {} => self.list_sessions().map(to_value),
            IpcRequest::InspectSession { session_id } => {
                self.inspect_session(&session_id).map(to_value)
            }
            IpcRequest::StartObserve { pid } => self
                .start_runtime(pid, SessionPreset::Safe, None)
                .map(to_value),
            IpcRequest::StartDryRun { pid } => self
                .start_runtime(pid, SessionPreset::Balanced, None)
                .map(to_value),
            IpcRequest::StartSession {
                pid,
                preset,
                confirmation,
            } => self
                .start_runtime(pid, preset, confirmation.as_deref())
                .map(to_value),
            IpcRequest::StopRuntime {} => Ok(to_value(self.stop_runtime())),
            IpcRequest::GetMemoryPlan { session_id } => self.memory_plan(&session_id).map(to_value),
            IpcRequest::ApplyMemoryLow { session_id } => {
                match self.managed_mutation_sender(&session_id) {
                    Ok(Some(sender)) => runtime::request_external_mutation(
                        &sender,
                        runtime::ExternalRuntimeMutation::ApplyMemoryLow,
                    )
                    .await
                    .map(|result| {
                        if let Some(verified) = result
                            .strip_prefix("applied-and-verified:")
                            .and_then(|value| value.parse::<u64>().ok())
                        {
                            self.record_memory_low_change(&session_id, verified, "apply");
                        }
                        to_value(result)
                    }),
                    Ok(None) => Err(anyhow::anyhow!(
                        "memory.low apply is only available inside a running Experimental session"
                    )),
                    Err(error) => Err(error),
                }
            }
            IpcRequest::RestoreMemoryLow { session_id } => {
                match self.managed_mutation_sender(&session_id) {
                    Ok(Some(sender)) => runtime::request_external_mutation(
                        &sender,
                        runtime::ExternalRuntimeMutation::RestoreMemoryLow,
                    )
                    .await
                    .map(|result| {
                        if let Ok(detail) = self.inspect_session(&session_id) {
                            if let Some(verified) = detail.memory_low_current_bytes {
                                self.record_memory_low_change(&session_id, verified, "restore");
                            }
                        }
                        to_value(result)
                    }),
                    Ok(None) => {
                        let config = self.config.clone();
                        tokio::task::spawn_blocking(move || {
                            memory::restore_session(&session_id, &config)
                        })
                        .await
                        .map_err(|error| anyhow::anyhow!("memory worker failed: {error}"))
                        .and_then(|result| result)
                        .map(to_value)
                    }
                    Err(error) => Err(error),
                }
            }
            IpcRequest::RunDoctor {} => self.run_doctor().map(to_value),
            IpcRequest::ExportDiagnostic {} => self.export_diagnostic().map(to_value),
            IpcRequest::ListSessionReports {} => SessionReportStore::discover()
                .and_then(|store| store.list())
                .map(to_value),
            IpcRequest::InspectSessionReport { report_id } => SessionReportStore::discover()
                .and_then(|store| store.load(&report_id))
                .map(to_value),
            IpcRequest::ExportSessionReport { report_id } => SessionReportStore::discover()
                .and_then(|store| {
                    store.load(&report_id)?;
                    let path = store.path(&report_id)?;
                    Ok(DiagnosticExportDto {
                        path: path.display().to_string(),
                        bytes: path.metadata()?.len(),
                    })
                })
                .map(to_value),
        };
        match result {
            Ok(data) => ResponseEnvelope::success(id, data),
            Err(error) => {
                self.event("error", "request", &error.to_string());
                ResponseEnvelope::failure(id, "backend-refused", error.to_string(), false)
            }
        }
    }

    fn check_rate_limit(&self, mutation: bool) -> std::result::Result<(), String> {
        let now = Instant::now();
        let mut limiter = self
            .limiter
            .lock()
            .map_err(|_| "rate limiter unavailable".to_owned())?;
        while limiter
            .requests
            .front()
            .is_some_and(|time| now.duration_since(*time) > Duration::from_secs(10))
        {
            limiter.requests.pop_front();
        }
        if limiter.requests.len() >= 80 {
            return Err("more than 80 requests in 10 seconds".to_owned());
        }
        if mutation
            && limiter
                .last_mutation
                .is_some_and(|time| now.duration_since(time) < Duration::from_millis(250))
        {
            return Err("mutating requests require a 250ms interval".to_owned());
        }
        limiter.requests.push_back(now);
        if mutation {
            limiter.last_mutation = Some(now);
        }
        Ok(())
    }

    fn get_status(&self) -> Result<crate::domain::ipc::StatusDto> {
        Ok(crate::domain::ipc::StatusDto {
            daemon_pid: std::process::id(),
            socket: self.socket.display().to_string(),
            runtime: self.runtime_status(),
            active_opt_ins: active_opt_ins(&self.config),
        })
    }

    fn get_snapshot(&self) -> Result<SnapshotDto> {
        let scan_started = Instant::now();
        let system = collect_system_metrics()?;
        let runtime = self.runtime_status();
        let process_metrics = runtime.pid.and_then(|pid| {
            ProcessCollector::new(pid)
                .ok()
                .and_then(|collector| collector.collect().ok())
        });
        let process = process_metrics.as_ref().map(|metrics| ProcessSnapshotDto {
            pid: metrics.identity.pid,
            name: metrics.command.clone(),
            rss_bytes: metrics.rss_bytes,
            tree_rss_bytes: metrics.tree_rss_bytes,
            tree_process_count: metrics.tree_process_count(),
        });
        let session = runtime
            .pid
            .and_then(|pid| self.running_session(pid).ok().flatten());
        let cgroup = session
            .as_ref()
            .and_then(|session| collect_cgroup_memory_metrics(&session.cgroup_path).ok());
        let memory_plan = session
            .as_ref()
            .and_then(|session| memory::plan_session(&session.id, &self.config).ok());
        let used = system
            .memory
            .total_bytes
            .saturating_sub(system.memory.available_bytes);
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("daemon state unavailable"))?;
        let (policy_state, policy_reasons) = state.report.as_ref().map_or_else(
            || (None, Vec::new()),
            |report| {
                (
                    report.latest_policy_state.clone(),
                    report.latest_policy_reasons.clone(),
                )
            },
        );
        let overhead = collect_overhead(&mut state.overhead_previous);
        let events = state.events.iter().cloned().collect();
        let event_queue_len = state.events.len();
        Ok(SnapshotDto {
            captured_unix_millis: unix_millis(),
            memory_total_bytes: system.memory.total_bytes,
            memory_available_bytes: system.memory.available_bytes,
            swap_total_bytes: system.memory.swap_total_bytes,
            swap_used_bytes: system.memory.swap_used_bytes,
            psi_some_avg10: system.pressure.as_ref().map(|pressure| pressure.some.avg10),
            psi_full_avg10: system
                .pressure
                .as_ref()
                .and_then(|pressure| pressure.full.as_ref())
                .map(|pressure| pressure.avg10),
            runtime,
            active_opt_ins: active_opt_ins(&self.config),
            policy_state,
            policy_reasons,
            process,
            cgroup_psi_some_avg10: cgroup
                .as_ref()
                .and_then(|metrics| metrics.pressure.as_ref())
                .map(|pressure| pressure.some.avg10),
            cgroup_psi_full_avg10: cgroup
                .as_ref()
                .and_then(|metrics| metrics.pressure.as_ref())
                .and_then(|pressure| pressure.full.as_ref())
                .map(|pressure| pressure.avg10),
            memory_current_bytes: cgroup.as_ref().map(|metrics| metrics.current_bytes),
            memory_low_original_bytes: session
                .as_ref()
                .and_then(|session| session.memory_protection.original_low_bytes),
            memory_low_current_bytes: cgroup.as_ref().and_then(|metrics| metrics.low_bytes),
            memory_low_suggested_bytes: memory_plan
                .as_ref()
                .map(|observed| observed.plan.suggested_low_bytes),
            memory_outside_cgroup_bytes: cgroup
                .as_ref()
                .map(|metrics| used.saturating_sub(metrics.current_bytes)),
            session_process_count: session
                .as_ref()
                .map_or(0, |session| session.known_processes.len()),
            oom_events: cgroup.as_ref().map_or(0, |metrics| metrics.oom_events),
            oom_kill_events: cgroup.as_ref().map_or(0, |metrics| metrics.oom_kill_events),
            major_faults: cgroup.as_ref().and_then(|metrics| metrics.stat.pgmajfault),
            fenrir_cpu_percent: overhead.cpu_percent,
            fenrir_rss_bytes: overhead.rss_bytes,
            fenrir_open_files: overhead.open_files,
            event_queue_len,
            telemetry_healthy: process_metrics.is_some() && system.pressure.is_some(),
            events,
            machine_recommendation: machine_recommendation(system.memory.total_bytes),
            snapshot_scan_duration_ms: scan_started.elapsed().as_millis().min(u128::from(u64::MAX))
                as u64,
        })
    }

    fn list_processes(&self) -> Result<Vec<ProcessDto>> {
        let processes = list_current_user_processes(256)?;
        let candidates = processes
            .iter()
            .map(|process| ProfileProcessCandidate {
                pid: process.pid,
                parent_pid: process.parent_pid,
                uid: process.uid,
                name: process.name.clone(),
                command: process.command.clone(),
                cgroup: process.cgroup.display().to_string(),
            })
            .collect::<Vec<_>>();
        let sober = detect_sober(&candidates);
        processes
            .into_iter()
            .map(|process| {
                let probable_game = probable_game(&process.name, &process.command);
                let compatibility_layer = compatibility_layer(&process.name, &process.command);
                Ok(ProcessDto {
                    pid: process.pid,
                    name: process.name,
                    command: process.command,
                    rss_bytes: process.rss_bytes,
                    cgroup: process.cgroup.display().to_string(),
                    eligible: process.eligible,
                    refusal_reason: process.refusal_reason,
                    probable_game,
                    compatibility_layer,
                    detected_profile: sober.as_ref().and_then(|profile| {
                        profile
                            .associated_pids
                            .contains(&process.pid)
                            .then(|| profile.clone())
                    }),
                })
            })
            .collect()
    }

    fn inspect_process(&self, pid: u32) -> Result<ProcessDto> {
        self.list_processes()?
            .into_iter()
            .find(|process| process.pid == pid)
            .context("PID is not a live process owned by this user")
    }

    fn list_sessions(&self) -> Result<Vec<SessionListItemDto>> {
        let journal =
            SessionJournal::discover()?.with_retention(self.config.journal.retention.clone());
        Ok(journal
            .list_session_ids()?
            .into_iter()
            .map(|id| match journal.load(&id) {
                Ok(session) => SessionListItemDto {
                    id,
                    initial_pid: Some(session.initial_pid),
                    mode: Some(format!("{:?}", session.mode)),
                    lifecycle: Some(format!("{:?}", session.lifecycle)),
                    updated_unix_seconds: Some(session.updated_unix_seconds),
                    error: None,
                },
                Err(error) => SessionListItemDto {
                    id,
                    initial_pid: None,
                    mode: None,
                    lifecycle: None,
                    updated_unix_seconds: None,
                    error: Some(error.to_string()),
                },
            })
            .collect())
    }

    fn inspect_session(&self, session_id: &str) -> Result<SessionDto> {
        let journal =
            SessionJournal::discover()?.with_retention(self.config.journal.retention.clone());
        let session = journal.load(session_id)?;
        let memory_low_current_bytes = fs::read_to_string(session.cgroup_path.join("memory.low"))
            .ok()
            .and_then(|value| value.trim().parse().ok());
        Ok(SessionDto {
            session,
            memory_low_current_bytes,
        })
    }

    fn start_runtime(
        &self,
        pid: u32,
        preset: SessionPreset,
        confirmation: Option<&str>,
    ) -> Result<RuntimeStatusDto> {
        let process = self.inspect_process(pid)?;
        if !process.eligible {
            bail!(process
                .refusal_reason
                .unwrap_or_else(|| "process is not eligible".to_owned()));
        }
        let mode = match preset {
            SessionPreset::Safe => CgroupMode::Observe,
            SessionPreset::Balanced => CgroupMode::DryRun,
            SessionPreset::Experimental => CgroupMode::Active,
        };
        if preset == SessionPreset::Experimental {
            let expected = format!("INICIAR EXPERIMENTAL {pid}");
            if confirmation != Some(expected.as_str()) {
                bail!("Experimental requires exact confirmation: {expected}");
            }
            let gates = active_opt_ins(&self.config);
            if !(gates.cgroup_enabled
                && gates.cgroup_mode_active
                && gates.runtime_active_enabled
                && gates.allow_active_run
                && gates.allow_process_move
                && gates.memory_low_enabled
                && gates.memory_low_active)
            {
                bail!("Experimental preset requires every existing Active and memory.low opt-in");
            }
            if !detect_environment_profile()?.active_mode_supported {
                bail!("Experimental preset requires Compatibility::Full");
            }
            validate_experimental_limits(
                collect_system_metrics()?.memory.total_bytes,
                self.config.memory_protection.adjustment_step_mb,
            )?;
        }
        let (cancel, receiver) = watch::channel(false);
        let (external, external_receiver) = if preset == SessionPreset::Experimental {
            let (sender, receiver) = runtime::external_runtime_channel(4);
            (Some(sender), Some(receiver))
        } else {
            (None, None)
        };
        let generation;
        let started_at = unix_seconds();
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("daemon state unavailable"))?;
            if state.runtime.is_some() {
                bail!("a managed runtime is already running");
            }
            state.generation = state.generation.saturating_add(1);
            generation = state.generation;
            state.last_error = None;
            state.runtime = Some(ManagedRuntime {
                pid,
                mode,
                preset,
                started_unix_seconds: started_at,
                cancel,
                external,
            });
            state.report = Some(ReportAccumulator::new(
                format!("report-{pid}-{started_at}-{generation}"),
                started_at,
                process.name.clone(),
                process
                    .detected_profile
                    .as_ref()
                    .filter(|profile| profile.auto_suggest)
                    .map(|profile| profile.id.clone()),
                preset,
                self.config.clone(),
            ));
        }
        self.event(
            "info",
            "runtime",
            &format!("starting {} ({mode:?}) for PID {pid}", preset.label()),
        );
        let config = self.config.clone();
        let sampler = self.clone();
        tokio::spawn(async move { sampler.sample_report(generation).await });
        let daemon = self.clone();
        tokio::spawn(async move {
            let result = runtime::run_with_cancel(
                pid,
                false,
                mode,
                config,
                Some(receiver),
                external_receiver,
                false,
            )
            .await;
            let final_error = result.err().map(|error| error.to_string());
            daemon.finalize_report(generation, final_error.clone());
            if let Ok(mut state) = daemon.state.lock() {
                if state.generation == generation {
                    state.runtime = None;
                    state.last_error = final_error;
                    let level = if state.last_error.is_some() {
                        "error"
                    } else {
                        "info"
                    }
                    .to_owned();
                    let message = state
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "runtime finalized cleanly".to_owned());
                    push_event(
                        &mut state.events,
                        EventDto {
                            unix_millis: unix_millis(),
                            level,
                            kind: "runtime".to_owned(),
                            message,
                        },
                    );
                }
            }
        });
        Ok(self.runtime_status())
    }

    fn stop_runtime(&self) -> RuntimeStatusDto {
        if let Ok(state) = self.state.lock() {
            if let Some(runtime) = &state.runtime {
                let _ = runtime.cancel.send(true);
            }
        }
        self.event("info", "runtime", "clean runtime stop requested");
        self.runtime_status()
    }

    fn runtime_status(&self) -> RuntimeStatusDto {
        match self.state.lock() {
            Ok(state) => RuntimeStatusDto {
                running: state.runtime.is_some(),
                pid: state.runtime.as_ref().map(|runtime| runtime.pid),
                mode: state
                    .runtime
                    .as_ref()
                    .map(|runtime| format!("{:?}", runtime.mode)),
                preset: state
                    .runtime
                    .as_ref()
                    .map(|runtime| runtime.preset.label().to_owned()),
                session_id: state.runtime.as_ref().and_then(|runtime| {
                    self.running_session(runtime.pid)
                        .ok()
                        .flatten()
                        .map(|session| session.id)
                }),
                started_unix_seconds: state
                    .runtime
                    .as_ref()
                    .map(|runtime| runtime.started_unix_seconds),
                last_error: state.last_error.clone(),
            },
            Err(_) => RuntimeStatusDto {
                running: false,
                pid: None,
                mode: None,
                preset: None,
                session_id: None,
                started_unix_seconds: None,
                last_error: Some("daemon state unavailable".to_owned()),
            },
        }
    }

    fn memory_plan(&self, session_id: &str) -> Result<MemoryPlanDto> {
        let observed = memory::plan_session(session_id, &self.config)?;
        Ok(memory_plan_dto(
            session_id.to_owned(),
            observed.plan,
            format!("{:?}", observed.recommendation),
        ))
    }

    fn running_session(&self, pid: u32) -> Result<Option<crate::domain::session::GameSession>> {
        let journal =
            SessionJournal::discover()?.with_retention(self.config.journal.retention.clone());
        for id in journal.list_session_ids()?.into_iter().rev() {
            if let Ok(session) = journal.load(&id) {
                if session.initial_pid == pid
                    && session.lifecycle == crate::domain::session::SessionLifecycle::Running
                {
                    return Ok(Some(session));
                }
            }
        }
        Ok(None)
    }

    fn latest_session(&self, pid: u32) -> Result<Option<GameSession>> {
        let journal =
            SessionJournal::discover()?.with_retention(self.config.journal.retention.clone());
        let mut latest = None;
        for id in journal.list_session_ids()? {
            if let Ok(session) = journal.load(&id) {
                if session.initial_pid == pid
                    && latest.as_ref().is_none_or(|current: &GameSession| {
                        session.updated_unix_seconds > current.updated_unix_seconds
                    })
                {
                    latest = Some(session);
                }
            }
        }
        Ok(latest)
    }

    fn managed_mutation_sender(
        &self,
        session_id: &str,
    ) -> Result<Option<runtime::ExternalRuntimeSender>> {
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("daemon state unavailable"))?;
        let Some(managed) = state.runtime.as_ref() else {
            return Ok(None);
        };
        if managed.preset != SessionPreset::Experimental {
            bail!("managed runtime is not Experimental");
        }
        let session = self
            .running_session(managed.pid)?
            .context("Experimental session is not Running yet")?;
        if session.id != session_id {
            bail!("session id does not match the managed Experimental runtime");
        }
        Ok(managed.external.clone())
    }

    async fn sample_report(self, generation: u64) {
        loop {
            let pid = match self.state.lock() {
                Ok(state) => match state.runtime.as_ref() {
                    Some(runtime) if state.generation == generation => runtime.pid,
                    _ => return,
                },
                Err(_) => return,
            };
            let system = collect_system_metrics().ok();
            let process = ProcessCollector::new(pid)
                .ok()
                .and_then(|collector| collector.collect().ok());
            let session = self.latest_session(pid).ok().flatten();
            let cgroup = session
                .as_ref()
                .and_then(|session| collect_cgroup_memory_metrics(&session.cgroup_path).ok());
            if let (Some(system), Some(process)) = (system, process) {
                if let Ok(mut state) = self.state.lock() {
                    let queue_len = state.events.len();
                    if let Some(report) = state.report.as_mut() {
                        let overhead = collect_overhead(&mut report.overhead_previous);
                        report.sample(
                            &system,
                            &process,
                            session.as_ref(),
                            cgroup.as_ref(),
                            &overhead,
                            queue_len,
                        );
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    fn finalize_report(&self, generation: u64, runtime_error: Option<String>) {
        let (pid, preset) = match self.state.lock() {
            Ok(state) => match state.runtime.as_ref() {
                Some(runtime) if state.generation == generation => (runtime.pid, runtime.preset),
                _ => return,
            },
            Err(_) => return,
        };
        let session = self.latest_session(pid).ok().flatten();
        let report = match self.state.lock() {
            Ok(mut state) if state.generation == generation => state
                .report
                .take()
                .map(|report| report.finish(session.as_ref(), preset, runtime_error)),
            _ => None,
        };
        let Some(report) = report else { return };
        match SessionReportStore::discover().and_then(|store| store.save(&report)) {
            Ok(path) => self.event(
                "info",
                "report",
                &format!("session report saved: {}", path.display()),
            ),
            Err(error) => self.event(
                "error",
                "report",
                &format!("session report failed: {error}"),
            ),
        }
    }

    fn run_doctor(&self) -> Result<DoctorDto> {
        let profile = detect_environment_profile()?;
        let mut checks = doctor_checks()
            .into_iter()
            .map(|check| DoctorCheckDto {
                name: check.name.to_owned(),
                status: match check.status {
                    CheckStatus::Available => "pass",
                    CheckStatus::Unavailable => "warn",
                    CheckStatus::PermissionRequired => "permission-required",
                }
                .to_owned(),
                detail: check.detail,
            })
            .collect::<Vec<_>>();
        checks.push(DoctorCheckDto {
            name: "ipc-socket".to_owned(),
            status: "pass".to_owned(),
            detail: "owner-only Unix socket; framed/versioned/bounded messages".to_owned(),
        });
        let journal = SessionJournal::discover()?;
        checks.push(DoctorCheckDto {
            name: "journal".to_owned(),
            status: "pass".to_owned(),
            detail: format!(
                "private journal available; {} sessions",
                journal.list_session_ids()?.len()
            ),
        });
        checks.push(DoctorCheckDto {
            name: "active-opt-ins".to_owned(),
            status: if active_opt_ins(&self.config).memory_low_active {
                "pass"
            } else {
                "warn"
            }
            .to_owned(),
            detail: "active and memory.low remain controlled by existing configuration gates"
                .to_owned(),
        });
        Ok(DoctorDto { profile, checks })
    }

    fn export_diagnostic(&self) -> Result<DiagnosticExportDto> {
        let mut report = self.run_doctor()?;
        report.profile.reasons = report
            .profile
            .reasons
            .into_iter()
            .map(|reason| {
                reason
                    .split_whitespace()
                    .map(|word| {
                        if word.starts_with('/') {
                            "<cgroup-path>"
                        } else {
                            word
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        let root = transport::runtime_directory()?.join("diagnostics");
        if !root.exists() {
            fs::DirBuilder::new().mode(0o700).create(&root)?;
        }
        transport::validate_private_directory(&root, unsafe { libc::geteuid() })?;
        let path = unique_diagnostic_path(&root);
        let payload = serde_json::to_vec_pretty(&report)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        Ok(DiagnosticExportDto {
            path: path.display().to_string(),
            bytes: payload.len() as u64,
        })
    }

    fn event(&self, level: &str, kind: &str, message: &str) {
        if let Ok(mut state) = self.state.lock() {
            push_event(
                &mut state.events,
                EventDto {
                    unix_millis: unix_millis(),
                    level: level.to_owned(),
                    kind: kind.to_owned(),
                    message: message.chars().take(240).collect(),
                },
            );
        }
    }

    fn record_memory_low_change(&self, session_id: &str, verified: u64, action: &str) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(report) = state.report.as_mut() {
                if report
                    .session_id
                    .as_deref()
                    .is_none_or(|id| id == session_id)
                {
                    report.record_memory_low(verified, action);
                }
            }
        }
    }
}

fn memory_plan_dto(
    session_id: String,
    plan: crate::domain::memory_protection::MemoryProtectionPlan,
    recommendation: String,
) -> MemoryPlanDto {
    MemoryPlanDto {
        session_id,
        current_low_bytes: plan.current_low_bytes,
        original_low_bytes: plan.original_low_bytes,
        suggested_low_bytes: plan.suggested_low_bytes,
        maximum_allowed_bytes: plan.maximum_allowed_bytes,
        game_current_bytes: plan.game_current_bytes,
        system_reserve_bytes: plan.system_reserve_bytes,
        desktop_reserve_bytes: plan.desktop_reserve_bytes,
        safety_margin_bytes: plan.safety_margin_bytes,
        applicable: plan.applicable,
        reason: plan.reason,
        warnings: plan.warnings,
        recommendation,
    }
}

struct Overhead {
    rss_bytes: u64,
    cpu_percent: f64,
    open_files: usize,
}

fn collect_overhead(previous: &mut Option<(Instant, u64)>) -> Overhead {
    let now = Instant::now();
    let ticks = self_ticks().unwrap_or_default();
    let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let cpu_percent = previous
        .map(|(at, old)| {
            let seconds = now.saturating_duration_since(at).as_secs_f64();
            if seconds > 0.0 {
                ticks.saturating_sub(old) as f64 / ticks_per_second / seconds * 100.0
            } else {
                0.0
            }
        })
        .unwrap_or_default();
    *previous = Some((now, ticks));
    Overhead {
        rss_bytes: self_rss().unwrap_or_default(),
        cpu_percent,
        open_files: fs::read_dir("/proc/self/fd")
            .map(|entries| entries.count())
            .unwrap_or_default(),
    }
}

fn self_ticks() -> Result<u64> {
    let source = fs::read_to_string("/proc/self/stat")?;
    let close = source.rfind(')').context("invalid self stat")?;
    let fields = source[close + 1..].split_whitespace().collect::<Vec<_>>();
    Ok(fields
        .get(11)
        .context("missing utime")?
        .parse::<u64>()?
        .saturating_add(fields.get(12).context("missing stime")?.parse::<u64>()?))
}

fn self_rss() -> Result<u64> {
    let source = fs::read_to_string("/proc/self/status")?;
    let kib = source
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next())
        .context("VmRSS unavailable")?
        .parse::<u64>()?;
    Ok(kib.saturating_mul(1024))
}

fn active_opt_ins(config: &Config) -> ActiveOptInsDto {
    ActiveOptInsDto {
        cgroup_enabled: config.cgroup.enabled,
        cgroup_mode_active: config.cgroup.mode == CgroupMode::Active,
        runtime_active_enabled: config.runtime.active_enabled,
        allow_active_run: config.runtime.experimental.allow_active_run,
        allow_process_move: config.cgroup.experimental.allow_process_move,
        memory_low_enabled: config.memory_protection.enabled,
        memory_low_active: config.memory_protection.mode == MemoryProtectionMode::Active,
    }
}

fn compatibility_layer(name: &str, command: &str) -> Option<String> {
    let value = format!("{name} {command}").to_ascii_lowercase();
    if value.contains("proton") || value.contains("steamapps/compatdata") {
        Some("Proton".to_owned())
    } else if value.contains("wine") || value.contains("wineserver") {
        Some("Wine".to_owned())
    } else {
        None
    }
}

fn probable_game(name: &str, command: &str) -> bool {
    let value = format!("{name} {command}").to_ascii_lowercase();
    compatibility_layer(name, command).is_some()
        || [
            "steam_app_",
            "gamescope",
            "lutris",
            "heroic",
            "-game",
            " game",
        ]
        .iter()
        .any(|marker| value.contains(marker))
}

fn validate_experimental_limits(total_memory_bytes: u64, adjustment_step_mb: u64) -> Result<()> {
    if adjustment_step_mb == 0 || adjustment_step_mb > 256 {
        bail!("Experimental first apply requires adjustment_step_mb between 1 and 256 MiB");
    }
    let machine = machine_recommendation(total_memory_bytes);
    if !machine.allow_experimental {
        bail!(
            "Experimental is blocked by the conservative {} machine profile",
            machine.tier
        );
    }
    Ok(())
}

impl ReportAccumulator {
    fn record_memory_low(&mut self, low: u64, action: &str) {
        if let Some(previous) = self.last_memory_low {
            if previous != low && self.memory_low_changes.len() < 64 {
                self.memory_low_changes.push(MemoryLowChange {
                    unix_seconds: unix_seconds(),
                    previous_bytes: previous,
                    target_bytes: low,
                    verified_bytes: low,
                    action: action.to_owned(),
                });
            }
        }
        self.last_memory_low = Some(low);
    }

    fn new(
        id: String,
        started_at: u64,
        process_name: String,
        profile_id: Option<String>,
        preset: SessionPreset,
        config: Config,
    ) -> Self {
        Self {
            id,
            session_id: None,
            started_at,
            started: Instant::now(),
            process_name: process_name.chars().take(128).collect(),
            profile_id,
            mode: preset_session_mode(preset),
            peak_game_memory_bytes: 0,
            minimum_available_memory_bytes: u64::MAX,
            peak_swap_bytes: 0,
            peak_global_psi: None,
            peak_cgroup_psi: None,
            oom_events: 0,
            oom_kill_events: 0,
            memory_low_changes: Vec::new(),
            last_memory_low: None,
            policy_transitions: Vec::new(),
            latest_policy_state: None,
            latest_policy_reasons: Vec::new(),
            policy: PolicyEngine::new(config),
            cpu_total: 0.0,
            peak_cpu: 0.0,
            initial_rss: 0,
            final_rss: 0,
            peak_rss: 0,
            initial_fds: 0,
            final_fds: 0,
            peak_fds: 0,
            peak_event_queue_len: 0,
            samples: 0,
            overhead_previous: None,
        }
    }

    fn sample(
        &mut self,
        system: &crate::domain::metrics::SystemMetrics,
        process: &crate::domain::process::ProcessMetrics,
        session: Option<&GameSession>,
        cgroup: Option<&crate::domain::cgroup::CgroupMemoryMetrics>,
        overhead: &Overhead,
        event_queue_len: usize,
    ) {
        self.session_id = session
            .map(|session| session.id.clone())
            .or(self.session_id.take());
        self.peak_game_memory_bytes = self.peak_game_memory_bytes.max(
            cgroup
                .map(|metrics| metrics.current_bytes)
                .unwrap_or(process.tree_rss_bytes),
        );
        self.minimum_available_memory_bytes = self
            .minimum_available_memory_bytes
            .min(system.memory.available_bytes);
        self.peak_swap_bytes = self.peak_swap_bytes.max(system.memory.swap_used_bytes);
        self.peak_global_psi = max_option(
            self.peak_global_psi,
            system.pressure.as_ref().map(|pressure| pressure.some.avg10),
        );
        self.peak_cgroup_psi = max_option(
            self.peak_cgroup_psi,
            cgroup
                .and_then(|metrics| metrics.pressure.as_ref())
                .map(|pressure| pressure.some.avg10),
        );
        if let Some(cgroup) = cgroup {
            self.oom_events = self.oom_events.max(cgroup.oom_events);
            self.oom_kill_events = self.oom_kill_events.max(cgroup.oom_kill_events);
            if let Some(low) = cgroup.low_bytes {
                let action = if self.last_memory_low.is_some_and(|previous| low > previous) {
                    "apply"
                } else {
                    "restore"
                };
                self.record_memory_low(low, action);
            }
        }
        let decision = self
            .policy
            .evaluate(self.started.elapsed(), system, process);
        let current = format!("{:?}", decision.state);
        let previous = self
            .latest_policy_state
            .clone()
            .unwrap_or_else(|| format!("{:?}", decision.previous_state));
        let reasons = sanitize_reasons(decision.reasons);
        if previous != current && self.policy_transitions.len() < 128 {
            self.policy_transitions.push(PolicyTransition {
                unix_seconds: unix_seconds(),
                from: previous,
                to: current.clone(),
                reasons: reasons.clone(),
            });
        }
        self.latest_policy_state = Some(current);
        self.latest_policy_reasons = reasons;
        if self.samples == 0 {
            self.initial_rss = overhead.rss_bytes;
            self.initial_fds = overhead.open_files;
        }
        self.samples = self.samples.saturating_add(1);
        self.cpu_total += overhead.cpu_percent;
        self.peak_cpu = self.peak_cpu.max(overhead.cpu_percent);
        self.final_rss = overhead.rss_bytes;
        self.peak_rss = self.peak_rss.max(overhead.rss_bytes);
        self.final_fds = overhead.open_files;
        self.peak_fds = self.peak_fds.max(overhead.open_files);
        self.peak_event_queue_len = self.peak_event_queue_len.max(event_queue_len);
    }

    fn finish(
        self,
        session: Option<&GameSession>,
        preset: SessionPreset,
        runtime_error: Option<String>,
    ) -> GameSessionReport {
        let ended_at = unix_seconds();
        let mut errors = session
            .map(|session| session.rollback_errors.clone())
            .unwrap_or_default();
        if let Some(error) = runtime_error {
            errors.push(error);
        }
        errors = sanitize_reasons(errors);
        let status = session
            .map(|session| format!("{:?}", session.rollback_status))
            .unwrap_or_else(|| {
                if preset == SessionPreset::Safe {
                    "Unnecessary".to_owned()
                } else {
                    "Unavailable".to_owned()
                }
            });
        let memory_low_restored = session.is_none_or(|session| {
            session.memory_protection.applied_low_bytes.is_none()
                && matches!(
                    session.memory_protection.restore_status,
                    MemoryLowRestoreStatus::NotRequired | MemoryLowRestoreStatus::Complete
                )
        });
        GameSessionReport {
            format: SESSION_REPORT_FORMAT.to_owned(),
            id: self.id,
            session_id: session
                .map(|session| session.id.clone())
                .or(self.session_id),
            started_at: self.started_at,
            ended_at,
            duration_seconds: ended_at.saturating_sub(self.started_at),
            process_name: self.process_name,
            profile_id: self.profile_id,
            mode: self.mode,
            peak_game_memory_bytes: self.peak_game_memory_bytes,
            minimum_available_memory_bytes: if self.minimum_available_memory_bytes == u64::MAX {
                0
            } else {
                self.minimum_available_memory_bytes
            },
            peak_swap_bytes: self.peak_swap_bytes,
            peak_global_psi: self.peak_global_psi,
            peak_cgroup_psi: self.peak_cgroup_psi,
            oom_events: self.oom_events,
            oom_kill_events: self.oom_kill_events,
            memory_low_changes: self.memory_low_changes,
            policy_transitions: self.policy_transitions,
            rollback_result: RollbackResult {
                status,
                errors,
                memory_low_restored,
            },
            runtime_overhead: RuntimeOverhead {
                average_cpu_percent: if self.samples == 0 {
                    0.0
                } else {
                    self.cpu_total / self.samples as f64
                },
                peak_cpu_percent: self.peak_cpu,
                peak_rss_bytes: self.peak_rss,
                initial_rss_bytes: self.initial_rss,
                final_rss_bytes: self.final_rss,
                initial_open_files: self.initial_fds,
                final_open_files: self.final_fds,
                peak_open_files: self.peak_fds,
                peak_event_queue_len: self.peak_event_queue_len,
                samples: self.samples,
            },
        }
    }
}

fn preset_session_mode(preset: SessionPreset) -> SessionMode {
    match preset {
        SessionPreset::Safe => SessionMode::ObserveOnly,
        SessionPreset::Balanced => SessionMode::DryRun,
        SessionPreset::Experimental => SessionMode::Active,
    }
}

fn max_option(current: Option<f64>, observed: Option<f64>) -> Option<f64> {
    match (current, observed) {
        (Some(current), Some(observed)) => Some(current.max(observed)),
        (Some(current), None) => Some(current),
        (None, Some(observed)) => Some(observed),
        (None, None) => None,
    }
}

fn sanitize_reasons(reasons: Vec<String>) -> Vec<String> {
    reasons
        .into_iter()
        .take(64)
        .map(|reason| {
            reason
                .split_whitespace()
                .map(|word| {
                    if word.starts_with('/') {
                        "<path>"
                    } else {
                        word
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(240)
                .collect()
        })
        .collect()
}

fn push_event(events: &mut VecDeque<EventDto>, event: EventDto) {
    if events.len() == MAX_EVENTS {
        events.pop_front();
    }
    events.push_back(event);
}

fn unique_diagnostic_path(root: &Path) -> PathBuf {
    for suffix in 0..1000_u16 {
        let path = root.join(format!("diagnostic-{}-{suffix:03}.json", unix_millis()));
        if !path.exists() {
            return path;
        }
    }
    root.join(format!("diagnostic-{}-overflow.json", unix_millis()))
}

fn to_value<T: Serialize>(value: T) -> serde_json::Value {
    serde_json::to_value(value)
        .unwrap_or_else(|error| serde_json::json!({ "serialization_error": error.to_string() }))
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{push_event, validate_experimental_limits, RateLimiter, MAX_EVENTS};
    use crate::domain::ipc::EventDto;
    use std::collections::VecDeque;

    #[test]
    fn event_buffer_is_bounded() {
        let mut events = VecDeque::new();
        for index in 0..MAX_EVENTS + 20 {
            push_event(
                &mut events,
                EventDto {
                    unix_millis: index as u128,
                    level: "info".to_owned(),
                    kind: "test".to_owned(),
                    message: index.to_string(),
                },
            );
        }
        assert_eq!(events.len(), MAX_EVENTS);
        assert_eq!(events.front().unwrap().message, "20");
    }

    #[test]
    fn rate_limiter_defaults_empty() {
        let limiter = RateLimiter::default();
        assert!(limiter.requests.is_empty());
        assert!(limiter.last_mutation.is_none());
    }

    #[test]
    fn experimental_is_blocked_at_two_gib_and_first_step_is_capped() {
        let gib = 1024 * 1024 * 1024;
        assert!(validate_experimental_limits(2 * gib, 256)
            .unwrap_err()
            .to_string()
            .contains("2 GiB"));
        assert!(validate_experimental_limits(8 * gib, 257)
            .unwrap_err()
            .to_string()
            .contains("between 1 and 256"));
        assert!(validate_experimental_limits(4 * gib, 256).is_ok());
    }
}

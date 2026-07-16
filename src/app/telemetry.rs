use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, SyncSender, TrySendError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};

use crate::{
    cli::{PolicyCommand, TelemetryCommand},
    config::Config,
    domain::{
        cgroup::{CgroupMemoryEvents, CgroupMemoryMetrics, CgroupMemoryStat},
        metrics::{MemoryMetrics, MemoryPressure, PressureLine, SystemMetrics},
        policy::{PolicyDecision, PolicyEngine, PressureState},
        process::ProcessIdentity,
        runtime::{
            CollectionHealth, MembershipSnapshot, MembershipSource, MemoryEventDeltaTracker,
            RuntimeBacklogMetrics, RuntimeHealthMetrics, RuntimeMetricsSnapshot,
        },
        telemetry::{
            estimate_memory_budget, state_name, MetricSource, TelemetrySample, TELEMETRY_VERSION,
        },
    },
    infrastructure::{
        cgroup::{collect_cgroup_memory_metrics, read_cgroup_members_recursive},
        cgroup_discovery::{diagnose_memory_controller, discover_cgroup_capabilities},
        procfs::{ProcessCollector, ProcessError},
        session_journal::last_journal_write_duration_ms,
        system::collect_system_metrics,
    },
};

pub async fn command(command: TelemetryCommand, config: &Config) -> Result<()> {
    match command {
        TelemetryCommand::Inspect { pid } => inspect(pid, config),
        TelemetryCommand::Record {
            pid,
            duration,
            output,
        } => record(pid, duration, output, config).await,
        TelemetryCommand::Analyze { file } => analyze(&file),
    }
}

pub fn policy_command(command: PolicyCommand, config: &Config) -> Result<()> {
    match command {
        PolicyCommand::Simulate { file } => simulate(&file, config),
        PolicyCommand::Compare { telemetry, configs } => compare(&telemetry, &configs),
    }
}

struct LiveTelemetry {
    process: ProcessCollector,
    cgroup_mount_root: Option<PathBuf>,
    cgroup_mount_point: Option<PathBuf>,
    cgroup_path: Option<PathBuf>,
    memory_deltas: MemoryEventDeltaTracker,
    policy: PolicyEngine,
    started: Instant,
    overhead: OverheadCollector,
    collection_failures: u64,
    integrated_gpu_hint: bool,
}

impl LiveTelemetry {
    fn new(pid: u32, config: &Config) -> Result<Self> {
        let process = ProcessCollector::new(pid)
            .with_context(|| format!("cannot inspect telemetry target PID {pid}"))?;
        let capabilities = discover_cgroup_capabilities(None)?;
        let details = process.details(pid)?;
        let cgroup_path = match (
            capabilities.mount_root.as_deref(),
            capabilities.mount_point.as_deref(),
        ) {
            (Some(root), Some(mount)) => details
                .cgroup
                .strip_prefix(root)
                .ok()
                .map(|suffix| mount.join(suffix)),
            _ => None,
        };
        Ok(Self {
            process,
            cgroup_mount_root: capabilities.mount_root,
            cgroup_mount_point: capabilities.mount_point,
            cgroup_path,
            memory_deltas: MemoryEventDeltaTracker::default(),
            policy: PolicyEngine::new(config.clone()),
            started: Instant::now(),
            overhead: OverheadCollector::new(),
            collection_failures: 0,
            integrated_gpu_hint: detect_gpu().1,
        })
    }

    fn sample(&mut self, config: &Config) -> Result<(TelemetrySample, PolicyDecision)> {
        let scan_started = Instant::now();
        let system = collect_system_metrics()?;
        let process = self.process.collect()?;
        let details = self.process.details(self.process.identity().pid)?;
        let current_cgroup_path = match (
            self.cgroup_mount_root.as_deref(),
            self.cgroup_mount_point.as_deref(),
        ) {
            (Some(root), Some(mount)) => details
                .cgroup
                .strip_prefix(root)
                .ok()
                .map(|suffix| mount.join(suffix)),
            _ => None,
        };
        if current_cgroup_path != self.cgroup_path {
            self.cgroup_path = current_cgroup_path;
            self.memory_deltas = MemoryEventDeltaTracker::default();
        }
        let mut collection_error = None;
        let cgroup =
            self.cgroup_path.as_deref().and_then(|path| {
                match collect_cgroup_memory_metrics(path) {
                    Ok(metrics) => Some(metrics),
                    Err(error) => {
                        self.collection_failures = self.collection_failures.saturating_add(1);
                        collection_error = Some(error.to_string());
                        None
                    }
                }
            });
        let membership_pids = self
            .cgroup_path
            .as_deref()
            .and_then(|path| read_cgroup_members_recursive(path).ok());
        let membership_count = membership_pids
            .as_ref()
            .map(Vec::len)
            .unwrap_or_else(|| process.tree_process_count());
        let membership_source = if membership_pids.is_some() {
            MetricSource::Cgroup
        } else {
            MetricSource::Procfs
        };
        let event_deltas = cgroup
            .as_ref()
            .map(|metrics| {
                self.memory_deltas.update(CgroupMemoryEvents {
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
        let snapshot = RuntimeMetricsSnapshot {
            system: system.clone(),
            cgroup: cgroup.clone(),
            membership: MembershipSnapshot {
                source: if membership_pids.is_some() {
                    MembershipSource::Cgroup
                } else {
                    MembershipSource::ProcessTree
                },
                processes: vec![self.process.identity().clone()],
                truncated: membership_count > config.runtime.membership.max_processes_per_cycle,
            },
            event_deltas,
            backlog: RuntimeBacklogMetrics {
                rescan_required: membership_count > config.runtime.membership.max_backlog,
                ..RuntimeBacklogMetrics::default()
            },
            runtime_health: RuntimeHealthMetrics {
                active_process_count: membership_count,
                scan_duration_ms: scan_started.elapsed().as_millis().min(u128::from(u64::MAX))
                    as u64,
                collection_failures: self.collection_failures,
                ..RuntimeHealthMetrics::default()
            },
            collection_health: CollectionHealth {
                healthy: collection_error.is_none(),
                consecutive_failures: u64::from(collection_error.is_some()),
                last_error: collection_error,
            },
        };
        let decision = if cgroup.is_some() {
            self.policy
                .evaluate_runtime(self.started.elapsed(), &snapshot, self.process.identity())
        } else {
            self.policy
                .evaluate(self.started.elapsed(), &system, &process)
        };
        let overhead = self.overhead.collect();
        let cgroup_pressure = cgroup
            .as_ref()
            .and_then(|metrics| metrics.pressure.as_ref());
        let sample = TelemetrySample {
            target_pid: self.process.identity().pid,
            target_start_time_ticks: self.process.identity().start_time_ticks,
            target_uid: self.process.identity().uid,
            timestamp_unix_ms: unix_millis(),
            elapsed_ms: self.started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            state: decision.state,
            memory_total_bytes: system.memory.total_bytes,
            memory_available_bytes: system.memory.available_bytes,
            swap_total_bytes: system.memory.swap_total_bytes,
            swap_used_bytes: system.memory.swap_used_bytes,
            global_psi_some_avg10: system.pressure.as_ref().map(|psi| psi.some.avg10),
            global_psi_full_avg10: system
                .pressure
                .as_ref()
                .and_then(|psi| psi.full.as_ref().map(|line| line.avg10)),
            cgroup_current_bytes: cgroup.as_ref().map(|metrics| metrics.current_bytes),
            cgroup_peak_bytes: cgroup.as_ref().and_then(|metrics| metrics.peak_bytes),
            cgroup_psi_some_avg10: cgroup_pressure.map(|psi| psi.some.avg10),
            cgroup_psi_full_avg10: cgroup_pressure
                .and_then(|psi| psi.full.as_ref().map(|line| line.avg10)),
            cgroup_pgmajfault: cgroup.as_ref().and_then(|metrics| metrics.stat.pgmajfault),
            auxiliary_tree_rss_bytes: process.tree_rss_bytes,
            membership_count,
            event_deltas,
            backlog_max: membership_count
                .saturating_sub(config.runtime.membership.max_processes_per_cycle),
            scan_duration_ms: scan_started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            collection_failures: self.collection_failures,
            fenrir_rss_bytes: overhead.rss_bytes,
            fenrir_cpu_percent: overhead.cpu_percent,
            open_files: overhead.open_files,
            event_queue_len: 0,
            mutation_queue_len: 0,
            coalesced_events: 0,
            journal_write_duration_ms: last_journal_write_duration_ms(),
            integrated_gpu_hint: self.integrated_gpu_hint,
            memory_source: if cgroup.is_some() {
                MetricSource::Cgroup
            } else {
                MetricSource::Fallback
            },
            membership_source,
            psi_source: if system.pressure.is_some() {
                MetricSource::GlobalPsi
            } else {
                MetricSource::Unavailable
            },
            rates: decision.signals.rates,
        };
        Ok((sample, decision))
    }
}

fn inspect(pid: u32, config: &Config) -> Result<()> {
    let mut collector = LiveTelemetry::new(pid, config)?;
    let (sample, decision) = collector.sample(config)?;
    let capabilities = discover_cgroup_capabilities(None)?;
    let diagnosis = diagnose_memory_controller(&capabilities, collector.cgroup_path.as_deref());
    let (gpu, integrated) = detect_gpu();
    let budget = estimate_memory_budget(
        &config.policy.budget,
        sample.memory_total_bytes,
        sample.memory_available_bytes,
        sample.swap_used_bytes,
        sample
            .cgroup_current_bytes
            .unwrap_or(sample.auxiliary_tree_rss_bytes),
        sample
            .memory_total_bytes
            .saturating_sub(sample.memory_available_bytes)
            .saturating_sub(
                sample
                    .cgroup_current_bytes
                    .unwrap_or(sample.auxiliary_tree_rss_bytes),
            ),
        integrated,
    );
    println!("TELEMETRY SNAPSHOT v{TELEMETRY_VERSION}");
    println!(
        "target:               {} start={} uid={}",
        sample.target_pid, sample.target_start_time_ticks, sample.target_uid
    );
    println!("policy state:         {:?}", decision.state);
    println!(
        "global available:     {} / {}",
        sample.memory_available_bytes, sample.memory_total_bytes
    );
    println!(
        "swap used:            {} / {}",
        sample.swap_used_bytes, sample.swap_total_bytes
    );
    println!(
        "cgroup current/peak:  {:?} / {:?}",
        sample.cgroup_current_bytes, sample.cgroup_peak_bytes
    );
    println!(
        "global/cgroup PSI:    {:?} / {:?}",
        sample.global_psi_some_avg10, sample.cgroup_psi_some_avg10
    );
    println!(
        "membership:           {} via {}",
        sample.membership_count,
        sample.membership_source.as_str()
    );
    println!(
        "rates bytes/s:        memory={} available={} swap={} pgmajfault/s={:.2}",
        sample.rates.memory_growth_bytes_per_second,
        sample.rates.available_memory_change_per_second,
        sample.rates.swap_growth_bytes_per_second,
        sample.rates.major_faults_per_second
    );
    println!(
        "Fenrir overhead:      rss={} cpu={:.2}% files={} scan={}ms",
        sample.fenrir_rss_bytes,
        sample.fenrir_cpu_percent,
        sample.open_files,
        sample.scan_duration_ms
    );
    println!("memory.current:       {:?}", diagnosis.state);
    println!("                      {}", diagnosis.reason);
    println!("GPU detection:        {gpu}");
    println!(
        "simulated protection: {} bytes",
        budget.suggested_game_protection_bytes
    );
    println!("recommendations:      {:?}", decision.recommendations);
    println!("No memory controls were written.");
    Ok(())
}

async fn record(
    pid: u32,
    duration_seconds: u64,
    output: Option<PathBuf>,
    config: &Config,
) -> Result<()> {
    if duration_seconds == 0 {
        bail!("--duration must be greater than zero");
    }
    let output = output
        .unwrap_or_else(|| PathBuf::from(format!("fenrir-telemetry-{pid}-{}.ftl", unix_millis())));
    let mut live = LiveTelemetry::new(pid, config)?;
    let writer = TelemetryWriter::start(&output, config)?;
    let deadline = Instant::now() + Duration::from_secs(duration_seconds);
    let interval = Duration::from_millis(config.telemetry.sample_interval_ms);
    loop {
        match live.sample(config) {
            Ok((sample, _)) => {
                writer.try_sample(sample.to_line());
            }
            Err(error)
                if matches!(
                    error.downcast_ref::<ProcessError>(),
                    Some(ProcessError::Exited(_))
                ) =>
            {
                break
            }
            Err(error) => return Err(error.context("telemetry collection failed")),
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(interval.min(deadline.saturating_duration_since(Instant::now()))).await;
    }
    let result = writer.finish()?;
    println!("Telemetry: {}", output.display());
    println!(
        "Samples written/dropped: {}/{}",
        result.samples_written, result.samples_dropped
    );
    println!(
        "Bytes: {} (limit reached: {})",
        result.bytes_written, result.limit_reached
    );
    println!("Format: FENRIR_TELEMETRY_V1 key=value lines");
    Ok(())
}

#[derive(Debug)]
struct WriterResult {
    samples_written: u64,
    samples_dropped: u64,
    bytes_written: u64,
    limit_reached: bool,
}

enum WriterMessage {
    Sample(String),
    Finish(mpsc::Sender<std::result::Result<WriterResult, String>>),
}

struct TelemetryWriter {
    sender: SyncSender<WriterMessage>,
    join: Option<thread::JoinHandle<()>>,
    dropped: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl TelemetryWriter {
    fn start(path: &Path, config: &Config) -> Result<Self> {
        if path.symlink_metadata().is_ok() {
            bail!(
                "refusing to overwrite existing telemetry file {}",
                path.display()
            );
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("failed to create telemetry file {}", path.display()))?;
        let (sender, receiver) = mpsc::sync_channel(config.telemetry.max_samples_in_memory);
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let writer_dropped = dropped.clone();
        let max_bytes = config.telemetry.max_file_size_mb.saturating_mul(1_048_576);
        let flush_interval = Duration::from_secs(config.telemetry.flush_interval_seconds);
        let join = thread::Builder::new()
            .name("fenrir-telemetry-writer".to_owned())
            .spawn(move || {
                telemetry_writer_loop(file, receiver, writer_dropped, max_bytes, flush_interval)
            })?;
        Ok(Self {
            sender,
            join: Some(join),
            dropped,
        })
    }

    fn try_sample(&self, line: String) -> bool {
        match self.sender.try_send(WriterMessage::Sample(line)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.dropped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    fn finish(mut self) -> Result<WriterResult> {
        let (result_tx, result_rx) = mpsc::channel();
        self.sender
            .send(WriterMessage::Finish(result_tx))
            .context("telemetry writer stopped")?;
        let result = result_rx
            .recv()
            .context("telemetry writer returned no result")?
            .map_err(anyhow::Error::msg)?;
        if let Some(join) = self.join.take() {
            join.join()
                .map_err(|_| anyhow::anyhow!("telemetry writer panicked"))?;
        }
        Ok(result)
    }
}

fn telemetry_writer_loop(
    file: File,
    receiver: mpsc::Receiver<WriterMessage>,
    dropped: std::sync::Arc<std::sync::atomic::AtomicU64>,
    max_bytes: u64,
    flush_interval: Duration,
) {
    let mut writer = BufWriter::new(file);
    let mut bytes = 0_u64;
    let mut samples = 0_u64;
    let mut limit_reached = false;
    let mut last_flush = Instant::now();
    for message in receiver {
        match message {
            WriterMessage::Sample(line) => {
                let line_bytes = line.len() as u64 + 1;
                if limit_reached || bytes.saturating_add(line_bytes) > max_bytes {
                    limit_reached = true;
                    dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
                if writeln!(writer, "{line}").is_err() {
                    limit_reached = true;
                    continue;
                }
                bytes += line_bytes;
                samples += 1;
                if last_flush.elapsed() >= flush_interval {
                    let _ = writer.flush();
                    last_flush = Instant::now();
                }
            }
            WriterMessage::Finish(reply) => {
                let result = writer
                    .flush()
                    .map(|()| WriterResult {
                        samples_written: samples,
                        samples_dropped: dropped.load(std::sync::atomic::Ordering::Relaxed),
                        bytes_written: bytes,
                        limit_reached,
                    })
                    .map_err(|error| error.to_string());
                let _ = reply.send(result);
                break;
            }
        }
    }
}

fn analyze(path: &Path) -> Result<()> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut summary = Analysis::default();
    let mut previous: Option<TelemetrySample> = None;
    for line in BufReader::new(file).lines() {
        let sample = TelemetrySample::parse(&line?)?;
        summary.observe(&sample, previous.as_ref());
        previous = Some(sample);
    }
    if summary.samples == 0 {
        bail!("telemetry file contains no samples");
    }
    summary.print(path);
    Ok(())
}

#[derive(Default)]
struct Analysis {
    samples: u64,
    peak_memory: u64,
    minimum_available: u64,
    peak_swap: u64,
    peak_psi: f64,
    oom: u64,
    oom_kill: u64,
    state_ms: BTreeMap<&'static str, u64>,
    membership_changes: u64,
    max_backlog: usize,
    max_failures: u64,
    cpu_sum: f64,
    cpu_peak: f64,
    rss_sum: u128,
    rss_peak: u64,
    scan_peak: u64,
}

impl Analysis {
    fn observe(&mut self, sample: &TelemetrySample, previous: Option<&TelemetrySample>) {
        if self.samples == 0 {
            self.minimum_available = sample.memory_available_bytes;
        }
        self.samples += 1;
        self.peak_memory = self.peak_memory.max(
            sample
                .cgroup_current_bytes
                .unwrap_or(sample.auxiliary_tree_rss_bytes),
        );
        self.minimum_available = self.minimum_available.min(sample.memory_available_bytes);
        self.peak_swap = self.peak_swap.max(sample.swap_used_bytes);
        self.peak_psi = self
            .peak_psi
            .max(sample.global_psi_some_avg10.unwrap_or_default())
            .max(sample.cgroup_psi_some_avg10.unwrap_or_default());
        self.oom = self.oom.saturating_add(sample.event_deltas.oom);
        self.oom_kill = self.oom_kill.saturating_add(sample.event_deltas.oom_kill);
        self.max_backlog = self.max_backlog.max(sample.backlog_max);
        self.max_failures = self.max_failures.max(sample.collection_failures);
        self.cpu_sum += sample.fenrir_cpu_percent;
        self.cpu_peak = self.cpu_peak.max(sample.fenrir_cpu_percent);
        self.rss_sum += u128::from(sample.fenrir_rss_bytes);
        self.rss_peak = self.rss_peak.max(sample.fenrir_rss_bytes);
        self.scan_peak = self.scan_peak.max(sample.scan_duration_ms);
        if let Some(previous) = previous {
            *self.state_ms.entry(state_name(previous.state)).or_default() +=
                sample.elapsed_ms.saturating_sub(previous.elapsed_ms);
            if previous.membership_count != sample.membership_count {
                self.membership_changes += 1;
            }
        }
    }

    fn print(&self, path: &Path) {
        println!("TELEMETRY ANALYSIS {}", path.display());
        println!("samples:                    {}", self.samples);
        println!("peak game/cgroup memory:    {}", self.peak_memory);
        println!("minimum MemAvailable:       {}", self.minimum_available);
        println!("peak swap used:             {}", self.peak_swap);
        println!("maximum PSI avg10:          {:.2}", self.peak_psi);
        println!(
            "OOM / OOM kill deltas:      {} / {}",
            self.oom, self.oom_kill
        );
        println!("time by state (ms):         {:?}", self.state_ms);
        println!("membership changes:         {}", self.membership_changes);
        println!(
            "max backlog/failures:       {}/{}",
            self.max_backlog, self.max_failures
        );
        println!(
            "Fenrir CPU mean/peak:       {:.3}% / {:.3}%",
            self.cpu_sum / self.samples as f64,
            self.cpu_peak
        );
        println!(
            "Fenrir RSS mean/peak:       {} / {}",
            self.rss_sum / u128::from(self.samples),
            self.rss_peak
        );
        println!("collector scan peak:        {}ms", self.scan_peak);
        println!(
            "file bytes:                 {}",
            fs::metadata(path).map(|m| m.len()).unwrap_or_default()
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PolicySimulationSummary {
    transitions: Vec<String>,
    first_reaction_ms: Option<u64>,
    state_ms: BTreeMap<String, u64>,
    oscillations: u64,
    false_positive_apparent: u64,
    recovering_ms: u64,
    recommendations: Vec<String>,
    lost_or_degraded_events: u64,
}

fn simulate_summary(path: &Path, config: &Config) -> Result<PolicySimulationSummary> {
    let file = File::open(path)?;
    let mut engine = PolicyEngine::new(config.clone());
    let mut previous_state = PressureState::Normal;
    let mut transitions = Vec::new();
    let mut oscillations = 0_u64;
    let mut first_reaction_ms = None;
    let mut false_positive_apparent = 0_u64;
    let mut last_transition_elapsed = 0_u64;
    let mut last_sample_elapsed = None;
    let mut state_ms = BTreeMap::new();
    let mut recommendations = HashSet::new();
    let mut lost_or_degraded_events = 0_u64;
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let sample = TelemetrySample::parse(&line)?;
        let snapshot = sample_snapshot(&sample);
        let identity = ProcessIdentity {
            pid: sample.target_pid,
            start_time_ticks: sample.target_start_time_ticks,
            uid: sample.target_uid,
        };
        let decision = engine.evaluate_runtime(
            Duration::from_millis(sample.elapsed_ms),
            &snapshot,
            &identity,
        );
        if let Some(previous_elapsed) = last_sample_elapsed {
            *state_ms
                .entry(state_name(previous_state).to_owned())
                .or_default() += sample.elapsed_ms.saturating_sub(previous_elapsed);
        }
        last_sample_elapsed = Some(sample.elapsed_ms);
        if decision.state != previous_state {
            if sample.elapsed_ms.saturating_sub(last_transition_elapsed)
                < config.telemetry.sample_interval_ms.saturating_mul(2)
            {
                oscillations += 1;
            }
            transitions.push(format!(
                "at={}ms {:?} -> {:?} reasons={:?}",
                sample.elapsed_ms, previous_state, decision.state, decision.reasons
            ));
            previous_state = decision.state;
            last_transition_elapsed = sample.elapsed_ms;
        }
        if decision.state != PressureState::Normal && first_reaction_ms.is_none() {
            first_reaction_ms = Some(sample.elapsed_ms);
        }
        if matches!(
            decision.state,
            PressureState::Elevated | PressureState::Critical | PressureState::Emergency
        ) && sample.memory_available_bytes > sample.memory_total_bytes / 4
            && sample.global_psi_some_avg10.unwrap_or_default() < config.psi.elevated_some_avg10
            && sample.event_deltas.oom == 0
        {
            false_positive_apparent += 1;
        }
        for recommendation in decision.recommendations {
            recommendations.insert(format!("{recommendation:?}"));
        }
        lost_or_degraded_events = lost_or_degraded_events.max(
            sample
                .coalesced_events
                .saturating_add(sample.collection_failures),
        );
    }
    let mut recommendations = recommendations.into_iter().collect::<Vec<_>>();
    recommendations.sort_unstable();
    let recovering_ms = state_ms.get("recovering").copied().unwrap_or_default();
    Ok(PolicySimulationSummary {
        transitions,
        first_reaction_ms,
        state_ms,
        oscillations,
        false_positive_apparent,
        recovering_ms,
        recommendations,
        lost_or_degraded_events,
    })
}

fn simulate(path: &Path, config: &Config) -> Result<()> {
    let summary = simulate_summary(path, config)?;
    for transition in &summary.transitions {
        println!("{transition}");
    }
    println!("POLICY SIMULATION");
    println!("transitions:                {}", summary.transitions.len());
    println!(
        "first reaction:             {:?}ms",
        summary.first_reaction_ms
    );
    println!("time by state:              {:?}", summary.state_ms);
    println!("rapid oscillations:         {}", summary.oscillations);
    println!(
        "apparent false positives:   {}",
        summary.false_positive_apparent
    );
    println!("time recovering:            {}ms", summary.recovering_ms);
    println!(
        "lost/degraded events:       {}",
        summary.lost_or_degraded_events
    );
    println!("simulated recommendations:  {:?}", summary.recommendations);
    println!("No live system access or memory-control writes were performed.");
    Ok(())
}

fn compare(telemetry: &Path, configs: &[PathBuf]) -> Result<()> {
    anyhow::ensure!(
        configs.len() >= 2,
        "policy compare requires at least two --config files"
    );
    let mut results = Vec::new();
    for path in configs {
        results.push((
            path,
            simulate_summary(telemetry, &Config::load(Some(path))?)?,
        ));
    }
    println!("POLICY COMPARISON {}", telemetry.display());
    for (path, summary) in &results {
        println!("CONFIG {}", path.display());
        println!("  transitions:          {:?}", summary.transitions);
        println!("  first reaction:       {:?}ms", summary.first_reaction_ms);
        println!("  time by state:        {:?}", summary.state_ms);
        println!("  recommendations:      {:?}", summary.recommendations);
        println!("  oscillations:         {}", summary.oscillations);
        println!(
            "  lost/degraded events: {}",
            summary.lost_or_degraded_events
        );
    }
    let baseline = &results[0].1;
    println!(
        "RELEVANT DIFFERENCES (relative to {})",
        results[0].0.display()
    );
    for (path, candidate) in results.iter().skip(1) {
        println!(
            "{} reaction={:?} transitions_delta={} recovering_delta={}ms oscillations_delta={} recommendation_set_changed={}",
            path.display(),
            candidate.first_reaction_ms,
            candidate.transitions.len() as i64 - baseline.transitions.len() as i64,
            candidate.recovering_ms as i128 - baseline.recovering_ms as i128,
            candidate.oscillations as i128 - baseline.oscillations as i128,
            candidate.recommendations != baseline.recommendations,
        );
    }
    println!("No configuration is ranked automatically; inspect the trade-offs above.");
    Ok(())
}

pub(crate) fn sample_snapshot(sample: &TelemetrySample) -> RuntimeMetricsSnapshot {
    let system = SystemMetrics {
        memory: MemoryMetrics {
            total_bytes: sample.memory_total_bytes,
            available_bytes: sample.memory_available_bytes,
            swap_total_bytes: sample.swap_total_bytes,
            swap_used_bytes: sample.swap_used_bytes,
        },
        pressure: pressure(sample.global_psi_some_avg10, sample.global_psi_full_avg10),
    };
    let cgroup = sample
        .cgroup_current_bytes
        .map(|current_bytes| CgroupMemoryMetrics {
            current_bytes,
            peak_bytes: sample.cgroup_peak_bytes,
            low_bytes: None,
            high_bytes: None,
            max_bytes: None,
            oom_events: sample.event_deltas.oom,
            oom_kill_events: sample.event_deltas.oom_kill,
            high_events: 0,
            max_events: 0,
            events_local: Some(CgroupMemoryEvents {
                oom_group_kill: sample.event_deltas.oom_group_kill,
                ..CgroupMemoryEvents::default()
            }),
            stat: CgroupMemoryStat {
                pgmajfault: sample.cgroup_pgmajfault,
                ..CgroupMemoryStat::default()
            },
            pressure: pressure(sample.cgroup_psi_some_avg10, sample.cgroup_psi_full_avg10),
        });
    RuntimeMetricsSnapshot {
        system,
        cgroup,
        membership: MembershipSnapshot {
            source: if sample.membership_source == MetricSource::Cgroup {
                MembershipSource::Cgroup
            } else {
                MembershipSource::ProcessTree
            },
            processes: vec![ProcessIdentity {
                pid: sample.target_pid,
                start_time_ticks: sample.target_start_time_ticks,
                uid: sample.target_uid,
            }],
            truncated: false,
        },
        event_deltas: sample.event_deltas,
        backlog: RuntimeBacklogMetrics {
            rescan_required: sample.backlog_max > 0,
            ..RuntimeBacklogMetrics::default()
        },
        runtime_health: RuntimeHealthMetrics {
            active_process_count: sample.membership_count,
            scan_duration_ms: sample.scan_duration_ms,
            collection_failures: sample.collection_failures,
            event_queue_len: sample.event_queue_len,
            mutation_queue_len: sample.mutation_queue_len,
            dropped_or_coalesced_events: sample.coalesced_events,
            journal_write_duration_ms: sample.journal_write_duration_ms,
            journal: Default::default(),
        },
        collection_health: CollectionHealth {
            healthy: sample.collection_failures == 0,
            consecutive_failures: sample.collection_failures,
            last_error: None,
        },
    }
}

fn pressure(some: Option<f64>, full: Option<f64>) -> Option<MemoryPressure> {
    some.map(|avg10| MemoryPressure {
        some: PressureLine {
            avg10,
            avg60: avg10,
            avg300: avg10,
            total_micros: 0,
        },
        full: full.map(|avg10| PressureLine {
            avg10,
            avg60: avg10,
            avg300: avg10,
            total_micros: 0,
        }),
    })
}

#[derive(Default)]
struct OverheadCollector {
    previous: Option<(Instant, u64)>,
}

#[derive(Default)]
struct OverheadSample {
    rss_bytes: u64,
    cpu_percent: f64,
    open_files: usize,
}

impl OverheadCollector {
    fn new() -> Self {
        Self::default()
    }
    fn collect(&mut self) -> OverheadSample {
        let now = Instant::now();
        let ticks = self_ticks().unwrap_or_default();
        let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let cpu_percent = self
            .previous
            .map(|(at, previous)| {
                let seconds = now.saturating_duration_since(at).as_secs_f64();
                if seconds > 0.0 {
                    ticks.saturating_sub(previous) as f64 / ticks_per_second / seconds * 100.0
                } else {
                    0.0
                }
            })
            .unwrap_or_default();
        self.previous = Some((now, ticks));
        OverheadSample {
            rss_bytes: self_rss().unwrap_or_default(),
            cpu_percent,
            open_files: fs::read_dir("/proc/self/fd")
                .map(|entries| entries.count())
                .unwrap_or_default(),
        }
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

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

fn detect_gpu() -> (String, bool) {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return ("unavailable".to_owned(), false);
    };
    let mut vendors = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("card") || name.to_string_lossy().contains('-') {
            continue;
        }
        if let Ok(vendor) = fs::read_to_string(entry.path().join("device/vendor")) {
            vendors.push(vendor.trim().to_owned());
        }
    }
    let integrated = vendors.len() == 1 && vendors.first().is_some_and(|vendor| vendor == "0x8086");
    if vendors.is_empty() {
        ("unavailable".to_owned(), false)
    } else {
        (
            format!("vendors={vendors:?} integrated_hint={integrated}"),
            integrated,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    use super::{sample_snapshot, telemetry_writer_loop, WriterMessage};
    use crate::{
        config::Config,
        domain::{
            policy::PolicyEngine,
            process::ProcessIdentity,
            session::{GameSession, SessionMode, SessionProcess},
            telemetry::TelemetrySample,
        },
        infrastructure::session_journal::{current_effective_uid, SessionJournal},
    };

    #[test]
    fn telemetry_writer_enforces_hard_file_limit() {
        let temp = tempfile::tempfile().expect("temp file");
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let dropped = std::sync::Arc::new(AtomicU64::new(0));
        let worker_dropped = dropped.clone();
        let join = std::thread::spawn(move || {
            telemetry_writer_loop(
                temp,
                rx,
                worker_dropped,
                8,
                std::time::Duration::from_secs(60),
            )
        });
        tx.send(WriterMessage::Sample("1234".to_owned()))
            .expect("first");
        tx.send(WriterMessage::Sample("5678".to_owned()))
            .expect("second");
        let (reply, result) = std::sync::mpsc::channel();
        tx.send(WriterMessage::Finish(reply)).expect("finish");
        let result = result.recv().expect("reply").expect("writer result");
        join.join().expect("writer");
        assert_eq!(result.samples_written, 1);
        assert!(result.limit_reached);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn recorded_samples_replay_deterministically() {
        let lines = [
            "v=1 pid=42 start=99 uid=1000 ts=1000 elapsed=0 state=normal mem_total=8589934592 mem_available=4294967296 swap_total=2147483648 swap_used=0 psi_some=0.000000 psi_full=0.000000 cg_current=1073741824 cg_peak=1073741824 cg_psi_some=0.000000 cg_psi_full=0.000000 cg_pgmajfault=10 tree_rss=1073741824 members=1 oom=0 oom_kill=0 oom_group_kill=0 backlog=0 scan_ms=1 failures=0 self_rss=10485760 self_cpu=0.100000 open_files=5 event_q=0 mutation_q=0 coalesced=0 journal_ms=0 igpu=false memory_source=cgroup membership_source=cgroup psi_source=global-psi rate_memory=0 rate_available=0 rate_swap=0 rate_pgmajfault=0.000000",
            "v=1 pid=42 start=99 uid=1000 ts=2000 elapsed=1000 state=elevated mem_total=8589934592 mem_available=3221225472 swap_total=2147483648 swap_used=134217728 psi_some=1.000000 psi_full=0.100000 cg_current=1610612736 cg_peak=1610612736 cg_psi_some=1.000000 cg_psi_full=0.100000 cg_pgmajfault=15 tree_rss=1610612736 members=2 oom=0 oom_kill=0 oom_group_kill=0 backlog=0 scan_ms=2 failures=0 self_rss=10485760 self_cpu=0.200000 open_files=5 event_q=0 mutation_q=0 coalesced=0 journal_ms=0 igpu=false memory_source=cgroup membership_source=cgroup psi_source=global-psi rate_memory=536870912 rate_available=-1073741824 rate_swap=134217728 rate_pgmajfault=5.000000",
        ];
        let samples = lines
            .iter()
            .map(|line| TelemetrySample::parse(line).expect("fixture sample"))
            .collect::<Vec<_>>();

        let replay = || {
            let mut engine = PolicyEngine::new(Config::default());
            samples
                .iter()
                .map(|sample| {
                    engine.evaluate_runtime(
                        Duration::from_millis(sample.elapsed_ms),
                        &sample_snapshot(sample),
                        &ProcessIdentity {
                            pid: sample.target_pid,
                            start_time_ticks: sample.target_start_time_ticks,
                            uid: sample.target_uid,
                        },
                    )
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(replay(), replay());
    }

    #[test]
    fn journal_save_is_independent_of_saturated_telemetry_queue() {
        let (telemetry_tx, _telemetry_rx) = std::sync::mpsc::sync_channel(1);
        telemetry_tx
            .try_send(WriterMessage::Sample("occupied".to_owned()))
            .expect("fill telemetry queue");
        assert!(telemetry_tx
            .try_send(WriterMessage::Sample("dropped".to_owned()))
            .is_err());

        let directory = tempfile::tempdir().expect("journal directory");
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))
            .expect("private journal directory");
        let uid = current_effective_uid().expect("effective uid");
        let journal = SessionJournal::at(directory.path().to_path_buf(), uid).expect("journal");
        let session = GameSession::new(
            "telemetry-priority-test".to_owned(),
            42,
            99,
            uid,
            PathBuf::from("/sys/fs/cgroup/telemetry-priority-test"),
            SessionMode::Active,
            1,
            vec![SessionProcess {
                pid: 42,
                start_time_ticks: 99,
                uid,
                command: "test".to_owned(),
                original_cgroup: PathBuf::from("/"),
                approved_for_move: true,
                moved: false,
                moved_unix_seconds: None,
            }],
        )
        .expect("session");

        let path = journal.save(&session).expect("critical journal write");
        assert!(path.is_file());
    }
}

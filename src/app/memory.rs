use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};

use crate::{
    cli::MemoryCommand,
    config::{CgroupMode, Config, MemoryProtectionMode},
    domain::{
        cgroup::{CgroupCapabilities, CgroupMemoryMetrics},
        memory_protection::{
            build_memory_protection_plan, MemoryProtectionInputs, MemoryProtectionPlan,
            MemoryProtectionRecommendation,
        },
        policy::PressureState,
        telemetry::MetricRates,
    },
    infrastructure::{
        cgroup::collect_cgroup_memory_metrics,
        cgroup_discovery::discover_cgroup_capabilities,
        environment::profile_from_capabilities,
        memory_low::{FsMemoryLowStore, MemoryProtectionExecutor, MemoryWriteGates},
        procfs::ProcessCollector,
        session_journal::SessionJournal,
        session_lock::SessionLock,
        system::collect_system_metrics,
    },
};

pub async fn command(command: MemoryCommand, config: &Config) -> Result<()> {
    match command {
        MemoryCommand::Inspect { pid } => inspect(pid, config),
        MemoryCommand::Plan { pid } => {
            let observed = observe_pid(pid, config)?;
            print_observation(&observed);
            print_plan(&observed.plan, &observed.recommendation);
            println!("Result: simulated; memory.low was not written");
            Ok(())
        }
        MemoryCommand::Apply { session } => apply(session, config.clone()).await,
        MemoryCommand::Restore { session } => restore(session, config.clone()).await,
        MemoryCommand::Watch { session } => watch(&session, config).await,
    }
}

fn inspect(pid: u32, config: &Config) -> Result<()> {
    let observed = observe_pid(pid, config)?;
    print_observation(&observed);
    Ok(())
}

async fn apply(session_id: String, config: Config) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let journal = SessionJournal::discover()?.with_retention(config.journal.retention.clone());
        let _lock = SessionLock::acquire(&journal, &session_id)?;
        let mut session = journal.load(&session_id)?;
        let observed = observe_cgroup(&session.cgroup_path, session.initial_pid, &config)?;
        print_observation(&observed);
        print_plan(&observed.plan, &observed.recommendation);
        if config.memory_protection.mode != MemoryProtectionMode::Active {
            println!(
                "Result: simulated; active mode was not selected and memory.low was not written"
            );
            return Ok(());
        }
        let capabilities = discover_cgroup_capabilities(session.cgroup_path.parent())?;
        let profile = profile_from_capabilities(&capabilities);
        let gates = MemoryWriteGates {
            compatibility: profile.compatibility,
            runtime_active: config.runtime.active_enabled
                && config.cgroup.mode == CgroupMode::Active,
            session_lock_held: true,
            telemetry_healthy: observed.inputs.telemetry_healthy,
            session_cgroup_validated: validate_session_cgroup(&session.cgroup_path, &capabilities),
        };
        let executor =
            MemoryProtectionExecutor::new(&config.memory_protection, &journal, &FsMemoryLowStore);
        let applied = executor.apply(&mut session, &observed.inputs, gates, || false)?;
        println!(
            "Applied and verified memory.low={}",
            applied.suggested_low_bytes
        );
        Ok(())
    })
    .await
    .context("memory mutation worker failed")?
}

async fn restore(session_id: String, config: Config) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let journal = SessionJournal::discover()?.with_retention(config.journal.retention.clone());
        let _lock = SessionLock::acquire(&journal, &session_id)?;
        let mut session = journal.load(&session_id)?;
        let capabilities = discover_cgroup_capabilities(session.cgroup_path.parent())?;
        let profile = profile_from_capabilities(&capabilities);
        let session_cgroup_validated = validate_session_cgroup(&session.cgroup_path, &capabilities);
        let executor =
            MemoryProtectionExecutor::new(&config.memory_protection, &journal, &FsMemoryLowStore);
        let status = executor.restore(
            &mut session,
            MemoryWriteGates {
                compatibility: profile.compatibility,
                runtime_active: config.runtime.active_enabled
                    && config.cgroup.mode == CgroupMode::Active,
                session_lock_held: true,
                telemetry_healthy: true,
                session_cgroup_validated,
            },
            || false,
        )?;
        println!("memory.low restore: {status:?}");
        Ok(())
    })
    .await
    .context("memory restore worker failed")?
}

async fn watch(session_id: &str, config: &Config) -> Result<()> {
    let journal = SessionJournal::discover()?.with_retention(config.journal.retention.clone());
    loop {
        let session = journal.load(session_id)?;
        let current = std::fs::read_to_string(session.cgroup_path.join("memory.low"))
            .unwrap_or_else(|error| format!("unavailable ({error})"));
        println!(
            "session={} lifecycle={:?} memory.low={} original={:?} applied={:?} pending={:?} restore={:?}",
            session.id,
            session.lifecycle,
            current.trim(),
            session.memory_protection.original_low_bytes,
            session.memory_protection.applied_low_bytes,
            session.memory_protection.pending_target_bytes,
            session.memory_protection.restore_status,
        );
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

pub(crate) struct Observation {
    pub cgroup_path: PathBuf,
    pub inputs: MemoryProtectionInputs,
    pub plan: MemoryProtectionPlan,
    pub recommendation: MemoryProtectionRecommendation,
}

fn observe_pid(pid: u32, config: &Config) -> Result<Observation> {
    let collector =
        ProcessCollector::new(pid).with_context(|| format!("cannot inspect PID {pid}"))?;
    let details = collector.details(pid)?;
    let capabilities = discover_cgroup_capabilities(None)?;
    let path = absolute_membership(&capabilities, &details.cgroup)?;
    observe_cgroup(&path, pid, config)
}

pub(crate) fn observe_cgroup(path: &Path, _pid: u32, config: &Config) -> Result<Observation> {
    let system = collect_system_metrics()?;
    let cgroup = collect_cgroup_memory_metrics(path)
        .with_context(|| format!("failed to inspect cgroup memory at {}", path.display()))?;
    let current_low = read_memory_low(path)?;
    let state = observed_state(config, &system, &cgroup);
    let telemetry_healthy =
        system.pressure.is_some() && cgroup.pressure.is_some() && cgroup.stat.pgmajfault.is_some();
    let used = system
        .memory
        .total_bytes
        .saturating_sub(system.memory.available_bytes);
    let outside = used.saturating_sub(cgroup.current_bytes);
    let inputs = MemoryProtectionInputs {
        total_ram_bytes: system.memory.total_bytes,
        mem_available_bytes: system.memory.available_bytes,
        swap_total_bytes: system.memory.swap_total_bytes,
        swap_used_bytes: system.memory.swap_used_bytes,
        current_low_bytes: current_low,
        original_low_bytes: current_low,
        game_current_bytes: cgroup.current_bytes,
        memory_outside_cgroup_bytes: outside,
        global_psi_some_avg10: system.pressure.as_ref().map(|psi| psi.some.avg10),
        cgroup_psi_some_avg10: cgroup.pressure.as_ref().map(|psi| psi.some.avg10),
        rates: MetricRates::default(),
        integrated_gpu: false,
        state,
        telemetry_healthy,
        seconds_since_adjustment: None,
        recovery_stable: false,
    };
    let (plan, recommendation) = build_memory_protection_plan(&config.memory_protection, &inputs);
    Ok(Observation {
        cgroup_path: path.to_path_buf(),
        inputs,
        plan,
        recommendation,
    })
}

pub(crate) fn plan_session(session_id: &str, config: &Config) -> Result<Observation> {
    let journal = SessionJournal::discover()?.with_retention(config.journal.retention.clone());
    let session = journal.load(session_id)?;
    observe_cgroup(&session.cgroup_path, session.initial_pid, config)
}

pub(crate) fn restore_session(session_id: &str, config: &Config) -> Result<String> {
    if config.memory_protection.mode != MemoryProtectionMode::Active {
        anyhow::bail!("memory.low restore requires memory_protection.mode='active'");
    }
    let journal = SessionJournal::discover()?.with_retention(config.journal.retention.clone());
    let _lock = SessionLock::acquire(&journal, session_id)?;
    let mut session = journal.load(session_id)?;
    let capabilities = discover_cgroup_capabilities(session.cgroup_path.parent())?;
    let profile = profile_from_capabilities(&capabilities);
    let session_cgroup_validated = validate_session_cgroup(&session.cgroup_path, &capabilities);
    let executor =
        MemoryProtectionExecutor::new(&config.memory_protection, &journal, &FsMemoryLowStore);
    let status = executor.restore(
        &mut session,
        MemoryWriteGates {
            compatibility: profile.compatibility,
            runtime_active: config.runtime.active_enabled
                && config.cgroup.mode == CgroupMode::Active,
            session_lock_held: true,
            telemetry_healthy: true,
            session_cgroup_validated,
        },
        || false,
    )?;
    Ok(format!("{status:?}"))
}

fn observed_state(
    config: &Config,
    system: &crate::domain::metrics::SystemMetrics,
    cgroup: &CgroupMemoryMetrics,
) -> PressureState {
    let available = system.memory.available_percent();
    let swap = system.memory.swap_used_percent();
    let psi_some = system
        .pressure
        .as_ref()
        .map_or(0.0, |psi| psi.some.avg10)
        .max(cgroup.pressure.as_ref().map_or(0.0, |psi| psi.some.avg10));
    let psi_full = system
        .pressure
        .as_ref()
        .and_then(|psi| psi.full.as_ref())
        .map_or(0.0, |psi| psi.avg10);
    if available <= config.memory.emergency_available_percent
        && (swap >= config.swap.emergency_used_percent
            || psi_full >= config.psi.emergency_full_avg10)
    {
        PressureState::Emergency
    } else if available <= config.memory.critical_available_percent
        && (swap >= config.swap.critical_used_percent || psi_some >= config.psi.critical_some_avg10)
    {
        PressureState::Critical
    } else if available <= config.memory.elevated_available_percent
        || psi_some >= config.psi.elevated_some_avg10
    {
        PressureState::Elevated
    } else {
        PressureState::Normal
    }
}

fn absolute_membership(capabilities: &CgroupCapabilities, membership: &Path) -> Result<PathBuf> {
    let root = capabilities
        .mount_root
        .as_deref()
        .context("cgroup mount root unavailable")?;
    let mount = capabilities
        .mount_point
        .as_deref()
        .context("cgroup mount point unavailable")?;
    let suffix = membership
        .strip_prefix(root)
        .context("PID membership is outside cgroup2 root")?;
    Ok(mount.join(suffix))
}

fn validate_session_cgroup(path: &Path, capabilities: &CgroupCapabilities) -> bool {
    let Some(mount) = capabilities.mount_point.as_deref() else {
        return false;
    };
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    let parent_authorized = canonical.parent().is_some_and(|parent| {
        capabilities
            .writable_directories
            .iter()
            .any(|candidate| candidate == parent)
            || capabilities.writable_base.as_deref() == Some(parent)
    });
    canonical.starts_with(mount) && parent_authorized && canonical.join("memory.low").is_file()
}

fn read_memory_low(path: &Path) -> Result<u64> {
    std::fs::read_to_string(path.join("memory.low"))?
        .trim()
        .parse::<u64>()
        .context("memory.low is not numeric")
}

fn print_observation(observed: &Observation) {
    println!("MEMORY.LOW INSPECTION");
    println!("cgroup:       {}", observed.cgroup_path.display());
    println!("policy state: {:?}", observed.inputs.state);
    println!("current:      {}", observed.inputs.current_low_bytes);
    println!("game current: {}", observed.inputs.game_current_bytes);
    println!("available:    {}", observed.inputs.mem_available_bytes);
    println!(
        "telemetry:    {}",
        if observed.inputs.telemetry_healthy {
            "healthy"
        } else {
            "degraded"
        }
    );
}

fn print_plan(plan: &MemoryProtectionPlan, recommendation: &MemoryProtectionRecommendation) {
    println!("MEMORY PROTECTION PLAN");
    println!(
        "current/original:  {}/{}",
        plan.current_low_bytes, plan.original_low_bytes
    );
    println!(
        "suggested/maximum: {}/{}",
        plan.suggested_low_bytes, plan.maximum_allowed_bytes
    );
    println!(
        "reserves S/D/M:    {}/{}/{}",
        plan.system_reserve_bytes, plan.desktop_reserve_bytes, plan.safety_margin_bytes
    );
    println!("applicable:        {}", plan.applicable);
    println!("recommendation:    {recommendation:?}");
    println!("reason:            {}", plan.reason);
    for warning in &plan.warnings {
        println!("warning:           {warning}");
    }
}

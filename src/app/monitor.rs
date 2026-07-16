use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::time::sleep;
use tracing::{debug, info, warn};

use crate::{
    config::Config,
    domain::policy::{PolicyEngine, PressureState},
    infrastructure::{
        procfs::{ProcessCollector, ProcessError},
        system::collect_system_metrics,
    },
};

pub async fn run(pid: u32, once: bool, config: Config, mode: &'static str) -> Result<()> {
    let collector = ProcessCollector::new(pid)
        .with_context(|| format!("cannot start a session for PID {pid}"))?;
    let identity = collector.identity();
    info!(
        pid = identity.pid,
        command = %collector.command(),
        start_time_ticks = identity.start_time_ticks,
        mode,
        dry_run = true,
        "starting Fenrir session"
    );

    let started_at = Instant::now();
    let mut engine = PolicyEngine::new(config.clone());
    let mut shutdown = Box::pin(shutdown_signal());

    loop {
        let system = collect_system_metrics().context("failed to collect system metrics")?;
        let process = match collector.collect() {
            Ok(process) => process,
            Err(ProcessError::Exited(_)) => {
                info!(pid, "game process ended; stopping session");
                break;
            }
            Err(error) => return Err(error).context("failed to collect game process tree"),
        };
        let decision = engine.evaluate(started_at.elapsed(), &system, &process);

        info!(
            pid,
            state = ?decision.state,
            previous_state = ?decision.previous_state,
            observed_level = ?decision.observed_level,
            available_percent = decision.signals.available_percent,
            swap_used_percent = decision.signals.swap_used_percent,
            psi_some_avg10 = ?decision.signals.psi_some_avg10,
            psi_full_avg10 = ?decision.signals.psi_full_avg10,
            game_rss_mib = process.rss_bytes as f64 / 1_048_576.0,
            game_tree_rss_mib = process.tree_rss_bytes as f64 / 1_048_576.0,
            game_tree_processes = process.tree_process_count(),
            growth_mib_per_minute = decision.signals.game_growth_mib_per_minute,
            reasons = ?decision.reasons,
            recommendations = ?decision.recommendations,
            dry_run = true,
            "policy sample"
        );

        if decision.state != decision.previous_state {
            warn!(
                from = ?decision.previous_state,
                to = ?decision.state,
                dry_run = true,
                "policy state changed"
            );
        }

        if decision.state == PressureState::Elevated {
            match collector.largest_processes_outside_tree(&process, 5) {
                Ok(processes) => {
                    for background in processes {
                        info!(
                            pid = background.pid,
                            command = %background.command,
                            rss_mib = background.rss_bytes as f64 / 1_048_576.0,
                            dry_run = true,
                            "large process outside game tree"
                        );
                    }
                }
                Err(error) => debug!(%error, "could not inspect background processes"),
            }
        }

        if once {
            break;
        }

        let interval_ms = match engine.state() {
            PressureState::Normal => config.poll_interval_ms,
            PressureState::Elevated
            | PressureState::Critical
            | PressureState::Emergency
            | PressureState::Recovering => config.high_pressure_poll_interval_ms,
        };

        tokio::select! {
            shutdown_result = &mut shutdown => {
                shutdown_result?;
                info!(pid, "shutdown signal received; stopping session");
                break;
            }
            _ = sleep(Duration::from_millis(interval_ms)) => {}
        }
    }

    info!(
        pid,
        dry_run = true,
        "Fenrir session stopped; no rollback was necessary"
    );
    Ok(())
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut terminate =
            signal(SignalKind::terminate()).context("failed to install SIGTERM signal handler")?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                result.context("failed to install SIGINT signal handler")?;
            }
            _ = terminate.recv() => {}
        }
    }

    #[cfg(not(unix))]
    tokio::signal::ctrl_c()
        .await
        .context("failed to install interrupt signal handler")?;

    Ok(())
}

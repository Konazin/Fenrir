mod corpus;
mod environment;
mod ipc;
mod memory;
mod monitor;
mod runtime;
pub mod runtime_control;
mod service;
pub mod session;
pub mod session_guard;
mod session_manager;
mod telemetry;

use anyhow::Result;

use crate::{
    cli::{Cli, Command, ConfigCommand},
    config::Config,
    infrastructure::system::{collect_system_metrics, doctor_checks, CheckStatus},
};

pub async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Inspect => inspect(),
        Command::Doctor => {
            doctor();
            Ok(())
        }
        Command::Daemon => {
            let config = Config::load(cli.config.as_deref())?;
            ipc::serve(config).await
        }
        Command::Service { command } => service::command(command),
        Command::Monitor(arguments) => {
            let config = Config::load(cli.config.as_deref())?;
            session_manager::warn_incomplete_sessions();
            if arguments.cgroup_mode.is_some() {
                anyhow::bail!(
                    "--cgroup-mode is available on 'run'; use 'session plan' with monitor"
                );
            }
            monitor::run(arguments.pid, arguments.once, config, "monitor").await
        }
        Command::Run(arguments) => {
            let config = Config::load(cli.config.as_deref())?;
            session_manager::warn_incomplete_sessions();
            runtime::run(
                arguments.pid,
                arguments.once,
                arguments.cgroup_mode.unwrap_or_default(),
                config,
            )
            .await
        }
        Command::Runtime { command } => {
            let config = Config::load(cli.config.as_deref())?;
            runtime::command(command, &config)
        }
        Command::Environment { command } => environment::command(command),
        Command::Corpus { command } => match command {
            crate::cli::CorpusCommand::Validate => corpus::validate(),
            crate::cli::CorpusCommand::Import { report } => corpus::import(&report),
            crate::cli::CorpusCommand::List => corpus::list(),
        },
        Command::Memory { command } => {
            let config = Config::load(cli.config.as_deref())?;
            memory::command(command, &config).await
        }
        Command::Telemetry { command } => {
            let config = Config::load(cli.config.as_deref())?;
            telemetry::command(command, &config).await
        }
        Command::Policy { command } => {
            let config = Config::load(cli.config.as_deref())?;
            telemetry::policy_command(command, &config)
        }
        Command::Config {
            command: ConfigCommand::Validate,
        } => {
            Config::load(cli.config.as_deref())?;
            match cli.config {
                Some(path) => println!("configuration is valid: {}", path.display()),
                None => println!("built-in configuration is valid"),
            }
            Ok(())
        }
        Command::Cgroup { command } => {
            let config = Config::load(cli.config.as_deref())?;
            session_manager::run_cgroup_command(command, &config)
        }
        Command::Session { command } => {
            let config = Config::load(cli.config.as_deref())?;
            tokio::task::spawn_blocking(move || {
                session_manager::run_session_command(command, &config)
            })
            .await
            .map_err(|error| anyhow::anyhow!("session worker failed: {error}"))?
        }
    }
}

fn inspect() -> Result<()> {
    let metrics = collect_system_metrics()?;
    println!(
        "memory total:     {}",
        format_bytes(metrics.memory.total_bytes)
    );
    println!(
        "memory available: {} ({:.1}%)",
        format_bytes(metrics.memory.available_bytes),
        metrics.memory.available_percent()
    );
    println!(
        "swap used:       {} / {} ({:.1}%)",
        format_bytes(metrics.memory.swap_used_bytes),
        format_bytes(metrics.memory.swap_total_bytes),
        metrics.memory.swap_used_percent()
    );
    match metrics.pressure {
        Some(pressure) => {
            println!(
                "PSI some:        avg10={:.2} avg60={:.2} avg300={:.2} total={}us",
                pressure.some.avg10,
                pressure.some.avg60,
                pressure.some.avg300,
                pressure.some.total_micros
            );
            if let Some(full) = pressure.full {
                println!(
                    "PSI full:        avg10={:.2} avg60={:.2} avg300={:.2} total={}us",
                    full.avg10, full.avg60, full.avg300, full.total_micros
                );
            } else {
                println!("PSI full:        unavailable");
            }
        }
        None => println!("memory PSI:      unavailable"),
    }
    Ok(())
}

fn doctor() {
    for check in doctor_checks() {
        let status = match check.status {
            CheckStatus::Available => "ok",
            CheckStatus::Unavailable => "unavailable",
            CheckStatus::PermissionRequired => "permission-required",
        };
        println!("{:<22} {:<20} {}", check.name, status, check.detail);
    }
    println!("\nDoctor is diagnostic only; it does not modify cgroups or kernel settings.");
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

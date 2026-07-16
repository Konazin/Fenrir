use std::path::PathBuf;

use clap::{ArgAction, ArgGroup, Parser, Subcommand};

use crate::config::CgroupMode;

#[derive(Debug, Parser)]
#[command(author, version, about)]
pub struct Cli {
    /// Configuration file. Built-in safe defaults are used when omitted.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Increase log verbosity (-v debug, -vv trace).
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Serve the private, versioned Unix IPC API used by the QA desktop UI.
    Daemon,
    /// Install and control the unprivileged systemd user service.
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// Monitor a game and report policy decisions without changing the system.
    Monitor(MonitorArgs),
    /// Run the bounded game-session runtime in observe, dry-run, or explicitly gated active mode.
    Run(MonitorArgs),
    /// Inspect and diagnose the concurrent runtime.
    Runtime {
        #[command(subcommand)]
        command: RuntimeCommand,
    },
    /// Inspect or export a sanitized compatibility profile.
    Environment {
        #[command(subcommand)]
        command: EnvironmentCommand,
    },
    /// Validate sanitized cgroup and telemetry fixtures.
    Corpus {
        #[command(subcommand)]
        command: CorpusCommand,
    },
    /// Inspect, plan, apply, or restore experimental memory.low protection.
    Memory {
        #[command(subcommand)]
        command: MemoryCommand,
    },
    /// Inspect, record, and analyze bounded runtime telemetry.
    Telemetry {
        #[command(subcommand)]
        command: TelemetryCommand,
    },
    /// Replay policy decisions offline from telemetry.
    Policy {
        #[command(subcommand)]
        command: PolicyCommand,
    },
    /// Display a snapshot of system memory, swap, and memory PSI.
    Inspect,
    /// Check whether the host exposes the facilities Fenrir will need.
    Doctor,
    /// Inspect and diagnose the cgroup v2 environment.
    Cgroup {
        #[command(subcommand)]
        command: CgroupCommand,
    },
    /// Plan and manage game-session cgroups.
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// Work with Fenrir configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Debug, Clone, Copy, Subcommand)]
pub enum ServiceCommand {
    /// Install the user unit without enabling or starting it.
    Install,
    /// Stop and remove the installed user unit.
    Uninstall,
    /// Start the installed user unit without enabling it.
    Start,
    /// Stop the user unit cleanly.
    Stop,
    /// Restart the user unit.
    Restart,
    /// Show whether the user unit is active.
    Status,
}

#[derive(Debug, Subcommand)]
pub enum EnvironmentCommand {
    /// Detect compatibility without modifying the host.
    Inspect,
    /// Write a private sanitized JSON report without overwriting files.
    Export {
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
    },
    /// Capture a versioned, sanitized report suitable for corpus import.
    Capture {
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub enum CorpusCommand {
    /// Validate all checked-in manifests, fixtures, and deterministic replays.
    Validate,
    /// Import a sanitized environment report as a deterministic real fixture.
    Import { report: PathBuf },
    /// List synthetic and imported environment fixtures.
    List,
}

#[derive(Debug, Subcommand)]
pub enum MemoryCommand {
    /// Inspect memory and cgroup inputs without writing.
    Inspect {
        #[arg(long)]
        pid: u32,
    },
    /// Calculate the memory.low plan without writing.
    Plan {
        #[arg(long)]
        pid: u32,
    },
    /// Apply the journaled memory.low plan for an existing session.
    Apply {
        #[arg(long)]
        session: String,
    },
    /// Restore the original journaled memory.low value.
    Restore {
        #[arg(long)]
        session: String,
    },
    /// Poll the journaled memory.low state without writing.
    Watch {
        #[arg(long)]
        session: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum TelemetryCommand {
    /// Collect and display one unified snapshot.
    Inspect {
        #[arg(long)]
        pid: u32,
    },
    /// Record bounded samples using the FENRIR_TELEMETRY_V1 line format.
    Record {
        #[arg(long)]
        pid: u32,
        #[arg(long)]
        duration: u64,
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Analyze a recorded telemetry file without accessing the live system.
    Analyze { file: PathBuf },
}

#[derive(Debug, Subcommand)]
pub enum PolicyCommand {
    /// Replay the policy deterministically over recorded telemetry.
    Simulate { file: PathBuf },
    /// Compare deterministic replay results without ranking configurations.
    Compare {
        #[arg(long, value_name = "FILE")]
        telemetry: PathBuf,
        #[arg(long = "config", value_name = "FILE", action = clap::ArgAction::Append)]
        configs: Vec<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum RuntimeCommand {
    /// Show runtime configuration and this Fenrir process' scheduling context.
    Inspect,
    /// Validate runtime safety gates and bounded-queue settings.
    Doctor,
}

#[derive(Debug, clap::Args)]
pub struct MonitorArgs {
    /// PID of the game's root process.
    #[arg(long)]
    pub pid: u32,

    /// Collect one sample and exit.
    #[arg(long)]
    pub once: bool,

    /// Plan cgroup lifecycle integration for this run.
    #[arg(long, value_enum)]
    pub cgroup_mode: Option<CgroupMode>,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Parse and validate a TOML configuration file (or built-in defaults).
    Validate,
}

#[derive(Debug, Subcommand)]
pub enum CgroupCommand {
    /// Show detected cgroup v2 paths, controllers, metrics, and permissions.
    Inspect,
    /// Classify cgroup capabilities as PASS, WARN, or FAIL.
    Doctor,
}

#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// List persisted sessions, including incomplete and corrupted journals.
    List,
    /// Inspect one persisted session journal.
    Inspect {
        #[arg(long)]
        session: String,
    },
    /// Generate a structured session plan without writing anything.
    Plan {
        #[arg(long)]
        pid: u32,
    },
    /// Create a session cgroup or show the exact dry-run plan.
    Create(SessionMutationArgs),
    /// Attach a process tree or show which PIDs would move.
    Attach(SessionMutationArgs),
    /// Roll back a journaled session safely and idempotently.
    Rollback(SessionRollbackArgs),
    /// Recover one or all incomplete sessions after a previous crash.
    Recover(SessionRecoverArgs),
}

#[derive(Debug, clap::Args)]
pub struct SessionMutationArgs {
    #[arg(long)]
    pub pid: u32,
    /// Journal the plan without cgroup writes (also the default).
    #[arg(long, conflicts_with = "active")]
    pub dry_run: bool,
    /// Permit active writes; also requires mode='active' in configuration.
    #[arg(long, conflicts_with = "dry_run")]
    pub active: bool,
}

#[derive(Debug, clap::Args)]
pub struct SessionRollbackArgs {
    #[arg(long)]
    pub session: String,
    /// Display the rollback plan without writing anything (also the default).
    #[arg(long, conflicts_with = "active")]
    pub dry_run: bool,
    /// Permit active rollback; also requires mode='active' in configuration.
    #[arg(long, conflicts_with = "dry_run")]
    pub active: bool,
}

#[derive(Debug, clap::Args)]
#[command(group(
    ArgGroup::new("recovery_target")
        .required(true)
        .args(["session", "all"])
))]
pub struct SessionRecoverArgs {
    #[arg(long)]
    pub session: Option<String>,
    #[arg(long)]
    pub all: bool,
    /// Display recovery decisions without changing cgroups or journals.
    #[arg(long, conflicts_with = "active")]
    pub dry_run: bool,
    /// Execute recovery; requires cgroup.mode='active'.
    #[arg(long, conflicts_with = "dry_run")]
    pub active: bool,
}

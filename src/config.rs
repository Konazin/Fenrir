use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub poll_interval_ms: u64,
    pub high_pressure_poll_interval_ms: u64,
    pub recovery_window_seconds: u64,
    pub memory: MemoryConfig,
    pub psi: PsiConfig,
    pub swap: SwapConfig,
    pub actions: ActionsConfig,
    pub cgroup: CgroupConfig,
    pub runtime: RuntimeConfig,
    pub journal: JournalConfig,
    pub memory_protection: MemoryProtectionConfig,
    pub telemetry: TelemetryConfig,
    pub policy: PolicyConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JournalConfig {
    pub retention: JournalRetentionConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JournalRetentionConfig {
    pub enabled: bool,
    pub max_file_size_mb: u64,
    pub max_checkpoints: usize,
    pub compact_after_checkpoints: usize,
    pub keep_recent_checkpoints: usize,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryProtectionMode {
    Disabled,
    #[default]
    Simulate,
    Active,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryProtectionConfig {
    pub enabled: bool,
    pub mode: MemoryProtectionMode,
    pub apply_on_state: String,
    pub restore_on_recovery: bool,
    pub restore_on_exit: bool,
    pub minimum_low_mb: u64,
    pub maximum_low_mb: u64,
    pub max_percent_of_total_ram: u8,
    pub system_reserve_mb: u64,
    pub desktop_reserve_mb: u64,
    pub safety_margin_mb: u64,
    pub adjustment_step_mb: u64,
    pub minimum_adjustment_interval_seconds: u64,
    pub recovery_stability_seconds: u64,
    pub experimental: MemoryProtectionExperimentalConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryProtectionExperimentalConfig {
    pub allow_memory_low_write: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TelemetryConfig {
    pub enabled: bool,
    pub sample_interval_ms: u64,
    pub max_samples_in_memory: usize,
    pub max_file_size_mb: u64,
    pub flush_interval_seconds: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    pub budget: PolicyBudgetConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyBudgetConfig {
    pub system_reserve_mb: u64,
    pub desktop_reserve_mb: u64,
    pub minimum_safety_margin_mb: u64,
    pub max_game_protection_percent: u8,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeConfig {
    pub active_enabled: bool,
    pub event_queue_capacity: usize,
    pub mutation_queue_capacity: usize,
    pub shutdown_timeout_seconds: u64,
    pub attach: RuntimeAttachConfig,
    pub membership: RuntimeMembershipConfig,
    pub cleanup: RuntimeCleanupConfig,
    pub journal: RuntimeJournalConfig,
    pub experimental: RuntimeExperimentalConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeJournalConfig {
    pub queue_capacity: usize,
    pub checkpoint_timeout_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeAttachConfig {
    pub max_rounds: usize,
    pub settle_delay_ms: u64,
    pub max_processes_per_round: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeMembershipConfig {
    pub normal_scan_interval_ms: u64,
    pub pressure_scan_interval_ms: u64,
    pub full_rescan_interval_seconds: u64,
    pub max_processes_per_cycle: usize,
    pub max_cycle_duration_ms: u64,
    pub max_backlog: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeCleanupConfig {
    pub remove_retry_count: usize,
    pub remove_retry_delay_ms: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeExperimentalConfig {
    pub allow_active_run: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryConfig {
    pub elevated_available_percent: f64,
    pub critical_available_percent: f64,
    pub emergency_available_percent: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PsiConfig {
    pub elevated_some_avg10: f64,
    pub critical_some_avg10: f64,
    pub emergency_full_avg10: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SwapConfig {
    pub critical_used_percent: f64,
    pub emergency_used_percent: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ActionsConfig {
    pub protect_game_cgroup: bool,
    pub manage_background_processes: bool,
    pub terminate_background_processes: bool,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum CgroupMode {
    Observe,
    #[default]
    DryRun,
    Active,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CgroupConfig {
    pub enabled: bool,
    pub mode: CgroupMode,
    pub base_path: PathBuf,
    pub session_prefix: String,
    pub cleanup_on_exit: bool,
    pub attach_descendants: bool,
    pub scan_descendants_interval_ms: u64,
    pub protected_process_names: Vec<String>,
    pub controllers: CgroupControllersConfig,
    pub experimental: CgroupExperimentalConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CgroupControllersConfig {
    pub memory: bool,
    pub cpu: bool,
    pub io: bool,
    pub pids: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CgroupExperimentalConfig {
    pub allow_process_move: bool,
    pub allow_subtree_control_write: bool,
}

#[derive(Debug, Error, PartialEq)]
pub enum ConfigError {
    #[error("{0} must be greater than zero")]
    Zero(&'static str),
    #[error("{0} must be between 0 and 100")]
    PercentRange(&'static str),
    #[error("memory thresholds must satisfy emergency < critical < elevated")]
    MemoryThresholdOrder,
    #[error("swap thresholds must satisfy critical < emergency")]
    SwapThresholdOrder,
    #[error("psi thresholds must be finite, non-negative, and elevated_some <= critical_some")]
    PsiThresholdOrder,
    #[error("high_pressure_poll_interval_ms must not exceed poll_interval_ms")]
    PollIntervalOrder,
    #[error("terminate_background_processes requires manage_background_processes")]
    UnsafeActionCombination,
    #[error("cgroup.scan_descendants_interval_ms must be greater than zero")]
    ZeroCgroupScanInterval,
    #[error("cgroup.session_prefix must contain only ASCII letters, digits, '-' or '_'")]
    InvalidSessionPrefix,
    #[error("cgroup active mode requires cgroup.enabled = true")]
    ActiveCgroupDisabled,
    #[error("cgroup experimental write flags require mode = 'active'")]
    ExperimentalWriteOutsideActiveMode,
    #[error("{0} must be greater than zero")]
    ZeroRuntimeValue(&'static str),
    #[error("runtime.experimental.allow_active_run requires runtime.active_enabled = true")]
    ActiveRunWithoutRuntime,
    #[error("active runtime opt-ins require cgroup.mode = 'active' and cgroup.enabled = true")]
    ActiveRuntimeWithoutCgroup,
    #[error("runtime.experimental.allow_active_run requires cgroup.experimental.allow_process_move = true")]
    ActiveRunWithoutProcessMove,
    #[error("runtime.membership.max_processes_per_cycle must not exceed max_backlog")]
    RuntimeCycleExceedsBacklog,
    #[error("{0} must be greater than zero")]
    ZeroTelemetryValue(&'static str),
    #[error("policy.budget.max_game_protection_percent must be between 1 and 100")]
    InvalidGameProtectionPercent,
    #[error("invalid journal retention configuration: {0}")]
    InvalidJournalRetention(&'static str),
    #[error("invalid memory protection configuration: {0}")]
    InvalidMemoryProtection(&'static str),
}

impl Default for Config {
    fn default() -> Self {
        Self {
            poll_interval_ms: 1_000,
            high_pressure_poll_interval_ms: 250,
            recovery_window_seconds: 15,
            memory: MemoryConfig::default(),
            psi: PsiConfig::default(),
            swap: SwapConfig::default(),
            actions: ActionsConfig::default(),
            cgroup: CgroupConfig::default(),
            runtime: RuntimeConfig::default(),
            journal: JournalConfig::default(),
            memory_protection: MemoryProtectionConfig::default(),
            telemetry: TelemetryConfig::default(),
            policy: PolicyConfig::default(),
        }
    }
}

impl Default for JournalRetentionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_file_size_mb: 16,
            max_checkpoints: 2_048,
            compact_after_checkpoints: 512,
            keep_recent_checkpoints: 64,
        }
    }
}

impl Default for MemoryProtectionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: MemoryProtectionMode::Simulate,
            apply_on_state: "Critical".to_owned(),
            restore_on_recovery: true,
            restore_on_exit: true,
            minimum_low_mb: 256,
            maximum_low_mb: 4_096,
            max_percent_of_total_ram: 50,
            system_reserve_mb: 1_536,
            desktop_reserve_mb: 768,
            safety_margin_mb: 512,
            adjustment_step_mb: 256,
            minimum_adjustment_interval_seconds: 10,
            recovery_stability_seconds: 20,
            experimental: MemoryProtectionExperimentalConfig::default(),
        }
    }
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            elevated_available_percent: 20.0,
            critical_available_percent: 12.0,
            emergency_available_percent: 7.0,
        }
    }
}

impl Default for PsiConfig {
    fn default() -> Self {
        Self {
            elevated_some_avg10: 5.0,
            critical_some_avg10: 15.0,
            emergency_full_avg10: 5.0,
        }
    }
}

impl Default for SwapConfig {
    fn default() -> Self {
        Self {
            critical_used_percent: 70.0,
            emergency_used_percent: 90.0,
        }
    }
}

impl Default for ActionsConfig {
    fn default() -> Self {
        Self {
            protect_game_cgroup: true,
            manage_background_processes: false,
            terminate_background_processes: false,
        }
    }
}

impl Default for CgroupConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: CgroupMode::DryRun,
            base_path: PathBuf::new(),
            session_prefix: "fenrir".to_owned(),
            cleanup_on_exit: true,
            attach_descendants: true,
            scan_descendants_interval_ms: 500,
            protected_process_names: Vec::new(),
            controllers: CgroupControllersConfig::default(),
            experimental: CgroupExperimentalConfig::default(),
        }
    }
}

impl Default for CgroupControllersConfig {
    fn default() -> Self {
        Self {
            memory: true,
            cpu: false,
            io: false,
            pids: false,
        }
    }
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            active_enabled: false,
            event_queue_capacity: 128,
            mutation_queue_capacity: 64,
            shutdown_timeout_seconds: 10,
            attach: RuntimeAttachConfig::default(),
            membership: RuntimeMembershipConfig::default(),
            cleanup: RuntimeCleanupConfig::default(),
            journal: RuntimeJournalConfig::default(),
            experimental: RuntimeExperimentalConfig::default(),
        }
    }
}

impl Default for RuntimeAttachConfig {
    fn default() -> Self {
        Self {
            max_rounds: 5,
            settle_delay_ms: 50,
            max_processes_per_round: 256,
        }
    }
}

impl Default for RuntimeMembershipConfig {
    fn default() -> Self {
        Self {
            normal_scan_interval_ms: 1_000,
            pressure_scan_interval_ms: 250,
            full_rescan_interval_seconds: 10,
            max_processes_per_cycle: 256,
            max_cycle_duration_ms: 50,
            max_backlog: 1_024,
        }
    }
}

impl Default for RuntimeCleanupConfig {
    fn default() -> Self {
        Self {
            remove_retry_count: 3,
            remove_retry_delay_ms: 100,
        }
    }
}

impl Default for RuntimeJournalConfig {
    fn default() -> Self {
        Self {
            queue_capacity: 32,
            checkpoint_timeout_ms: 5_000,
        }
    }
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            sample_interval_ms: 1_000,
            max_samples_in_memory: 300,
            max_file_size_mb: 64,
            flush_interval_seconds: 5,
        }
    }
}

impl Default for PolicyBudgetConfig {
    fn default() -> Self {
        Self {
            system_reserve_mb: 1_536,
            desktop_reserve_mb: 768,
            minimum_safety_margin_mb: 512,
            max_game_protection_percent: 70,
        }
    }
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let config = match path {
            Some(path) => {
                let source = fs::read_to_string(path)
                    .with_context(|| format!("failed to read configuration {}", path.display()))?;
                toml::from_str(&source)
                    .with_context(|| format!("failed to parse configuration {}", path.display()))?
            }
            None => Self::default(),
        };
        config.validate().context("invalid Fenrir configuration")?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.poll_interval_ms == 0 {
            return Err(ConfigError::Zero("poll_interval_ms"));
        }
        if self.high_pressure_poll_interval_ms == 0 {
            return Err(ConfigError::Zero("high_pressure_poll_interval_ms"));
        }
        if self.recovery_window_seconds == 0 {
            return Err(ConfigError::Zero("recovery_window_seconds"));
        }
        if self.high_pressure_poll_interval_ms > self.poll_interval_ms {
            return Err(ConfigError::PollIntervalOrder);
        }

        for (name, value) in [
            (
                "memory.elevated_available_percent",
                self.memory.elevated_available_percent,
            ),
            (
                "memory.critical_available_percent",
                self.memory.critical_available_percent,
            ),
            (
                "memory.emergency_available_percent",
                self.memory.emergency_available_percent,
            ),
            (
                "swap.critical_used_percent",
                self.swap.critical_used_percent,
            ),
            (
                "swap.emergency_used_percent",
                self.swap.emergency_used_percent,
            ),
        ] {
            if !value.is_finite() || !(0.0..=100.0).contains(&value) {
                return Err(ConfigError::PercentRange(name));
            }
        }

        if !(self.memory.emergency_available_percent < self.memory.critical_available_percent
            && self.memory.critical_available_percent < self.memory.elevated_available_percent)
        {
            return Err(ConfigError::MemoryThresholdOrder);
        }
        if self.swap.critical_used_percent >= self.swap.emergency_used_percent {
            return Err(ConfigError::SwapThresholdOrder);
        }
        if !self.psi.elevated_some_avg10.is_finite()
            || !self.psi.critical_some_avg10.is_finite()
            || !self.psi.emergency_full_avg10.is_finite()
            || self.psi.elevated_some_avg10 < 0.0
            || self.psi.critical_some_avg10 < self.psi.elevated_some_avg10
            || self.psi.emergency_full_avg10 < 0.0
        {
            return Err(ConfigError::PsiThresholdOrder);
        }
        if self.actions.terminate_background_processes && !self.actions.manage_background_processes
        {
            return Err(ConfigError::UnsafeActionCombination);
        }
        if self.cgroup.scan_descendants_interval_ms == 0 {
            return Err(ConfigError::ZeroCgroupScanInterval);
        }
        if self.cgroup.session_prefix.is_empty()
            || !self.cgroup.session_prefix.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
            })
        {
            return Err(ConfigError::InvalidSessionPrefix);
        }
        if self.cgroup.mode == CgroupMode::Active && !self.cgroup.enabled {
            return Err(ConfigError::ActiveCgroupDisabled);
        }
        if self.cgroup.mode != CgroupMode::Active
            && (self.cgroup.experimental.allow_process_move
                || self.cgroup.experimental.allow_subtree_control_write)
        {
            return Err(ConfigError::ExperimentalWriteOutsideActiveMode);
        }
        for (name, value) in [
            (
                "runtime.event_queue_capacity",
                self.runtime.event_queue_capacity as u64,
            ),
            (
                "runtime.mutation_queue_capacity",
                self.runtime.mutation_queue_capacity as u64,
            ),
            (
                "runtime.shutdown_timeout_seconds",
                self.runtime.shutdown_timeout_seconds,
            ),
            (
                "runtime.attach.max_rounds",
                self.runtime.attach.max_rounds as u64,
            ),
            (
                "runtime.attach.max_processes_per_round",
                self.runtime.attach.max_processes_per_round as u64,
            ),
            (
                "runtime.attach.settle_delay_ms",
                self.runtime.attach.settle_delay_ms,
            ),
            (
                "runtime.membership.normal_scan_interval_ms",
                self.runtime.membership.normal_scan_interval_ms,
            ),
            (
                "runtime.membership.pressure_scan_interval_ms",
                self.runtime.membership.pressure_scan_interval_ms,
            ),
            (
                "runtime.membership.full_rescan_interval_seconds",
                self.runtime.membership.full_rescan_interval_seconds,
            ),
            (
                "runtime.membership.max_processes_per_cycle",
                self.runtime.membership.max_processes_per_cycle as u64,
            ),
            (
                "runtime.membership.max_cycle_duration_ms",
                self.runtime.membership.max_cycle_duration_ms,
            ),
            (
                "runtime.membership.max_backlog",
                self.runtime.membership.max_backlog as u64,
            ),
            (
                "runtime.cleanup.remove_retry_count",
                self.runtime.cleanup.remove_retry_count as u64,
            ),
            (
                "runtime.cleanup.remove_retry_delay_ms",
                self.runtime.cleanup.remove_retry_delay_ms,
            ),
            (
                "runtime.journal.queue_capacity",
                self.runtime.journal.queue_capacity as u64,
            ),
            (
                "runtime.journal.checkpoint_timeout_ms",
                self.runtime.journal.checkpoint_timeout_ms,
            ),
        ] {
            if value == 0 {
                return Err(ConfigError::ZeroRuntimeValue(name));
            }
        }
        if self.runtime.experimental.allow_active_run && !self.runtime.active_enabled {
            return Err(ConfigError::ActiveRunWithoutRuntime);
        }
        if (self.runtime.active_enabled || self.runtime.experimental.allow_active_run)
            && (self.cgroup.mode != CgroupMode::Active || !self.cgroup.enabled)
        {
            return Err(ConfigError::ActiveRuntimeWithoutCgroup);
        }
        if self.runtime.experimental.allow_active_run
            && !self.cgroup.experimental.allow_process_move
        {
            return Err(ConfigError::ActiveRunWithoutProcessMove);
        }
        if self.runtime.membership.max_processes_per_cycle > self.runtime.membership.max_backlog {
            return Err(ConfigError::RuntimeCycleExceedsBacklog);
        }
        for (name, value) in [
            (
                "telemetry.sample_interval_ms",
                self.telemetry.sample_interval_ms,
            ),
            (
                "telemetry.max_samples_in_memory",
                self.telemetry.max_samples_in_memory as u64,
            ),
            (
                "telemetry.max_file_size_mb",
                self.telemetry.max_file_size_mb,
            ),
            (
                "telemetry.flush_interval_seconds",
                self.telemetry.flush_interval_seconds,
            ),
        ] {
            if value == 0 {
                return Err(ConfigError::ZeroTelemetryValue(name));
            }
        }
        if !(1..=100).contains(&self.policy.budget.max_game_protection_percent) {
            return Err(ConfigError::InvalidGameProtectionPercent);
        }
        let retention = &self.journal.retention;
        if retention.max_file_size_mb == 0
            || retention.max_checkpoints == 0
            || retention.compact_after_checkpoints == 0
            || retention.keep_recent_checkpoints == 0
        {
            return Err(ConfigError::InvalidJournalRetention(
                "values must be greater than zero",
            ));
        }
        if retention.keep_recent_checkpoints >= retention.compact_after_checkpoints
            || retention.compact_after_checkpoints > retention.max_checkpoints
        {
            return Err(ConfigError::InvalidJournalRetention(
                "keep_recent < compact_after <= max_checkpoints is required",
            ));
        }
        let protection = &self.memory_protection;
        if protection.minimum_low_mb == 0
            || protection.maximum_low_mb < protection.minimum_low_mb
            || protection.adjustment_step_mb == 0
            || protection.minimum_adjustment_interval_seconds == 0
            || protection.recovery_stability_seconds == 0
            || !(1..=100).contains(&protection.max_percent_of_total_ram)
        {
            return Err(ConfigError::InvalidMemoryProtection(
                "invalid bounds or zero interval",
            ));
        }
        if protection.apply_on_state != "Critical" {
            return Err(ConfigError::InvalidMemoryProtection(
                "apply_on_state must be 'Critical'",
            ));
        }
        Ok(())
    }
}

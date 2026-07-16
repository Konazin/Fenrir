use std::fs;

use fenrir::config::{CgroupMode, Config, ConfigError, MemoryProtectionMode};
use tempfile::tempdir;

#[test]
fn loads_partial_configuration_over_safe_defaults() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("fenrir.toml");
    fs::write(
        &path,
        "poll_interval_ms = 2000\n[memory]\nelevated_available_percent = 25\n",
    )
    .expect("write configuration");

    let config = Config::load(Some(&path)).expect("valid configuration");

    assert_eq!(config.poll_interval_ms, 2_000);
    assert_eq!(config.high_pressure_poll_interval_ms, 250);
    assert_eq!(config.memory.elevated_available_percent, 25.0);
    assert_eq!(config.memory.critical_available_percent, 12.0);
}

#[test]
fn rejects_thresholds_in_the_wrong_order() {
    let mut config = Config::default();
    config.memory.emergency_available_percent = 15.0;

    assert_eq!(config.validate(), Err(ConfigError::MemoryThresholdOrder));
}

#[test]
fn rejects_unknown_configuration_fields() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("fenrir.toml");
    fs::write(&path, "magical_cache_cleaner = true\n").expect("write configuration");

    let error = Config::load(Some(&path)).expect_err("unknown field must fail");

    assert!(error.to_string().contains("failed to parse configuration"));
}

#[test]
fn automatic_termination_requires_explicit_background_management() {
    let mut config = Config::default();
    config.actions.terminate_background_processes = true;

    assert_eq!(config.validate(), Err(ConfigError::UnsafeActionCombination));
}

#[test]
fn cgroup_active_mode_and_experimental_writes_fail_closed() {
    let mut config = Config::default();
    config.cgroup.experimental.allow_process_move = true;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ExperimentalWriteOutsideActiveMode)
    );

    config.cgroup.mode = CgroupMode::Active;
    assert!(config.validate().is_ok());

    config.cgroup.enabled = false;
    assert_eq!(config.validate(), Err(ConfigError::ActiveCgroupDisabled));
}

#[test]
fn active_runtime_requires_all_configuration_gates() {
    let mut config = Config::default();
    config.runtime.experimental.allow_active_run = true;
    assert_eq!(config.validate(), Err(ConfigError::ActiveRunWithoutRuntime));

    config.runtime.active_enabled = true;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ActiveRuntimeWithoutCgroup)
    );

    config.cgroup.mode = CgroupMode::Active;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ActiveRunWithoutProcessMove)
    );

    config.cgroup.experimental.allow_process_move = true;
    assert!(config.validate().is_ok());
}

#[test]
fn runtime_queues_and_scan_limits_fail_closed() {
    let mut config = Config::default();
    config.runtime.event_queue_capacity = 0;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ZeroRuntimeValue(
            "runtime.event_queue_capacity"
        ))
    );

    config.runtime.event_queue_capacity = 1;
    config.runtime.membership.max_processes_per_cycle = 10;
    config.runtime.membership.max_backlog = 9;
    assert_eq!(
        config.validate(),
        Err(ConfigError::RuntimeCycleExceedsBacklog)
    );
}

#[test]
fn telemetry_and_policy_budget_have_bounded_defaults() {
    let config = Config::default();

    assert!(!config.telemetry.enabled);
    assert_eq!(config.telemetry.sample_interval_ms, 1_000);
    assert_eq!(config.telemetry.max_samples_in_memory, 300);
    assert_eq!(config.telemetry.max_file_size_mb, 64);
    assert_eq!(config.telemetry.flush_interval_seconds, 5);
    assert_eq!(config.policy.budget.max_game_protection_percent, 70);
    assert_eq!(config.runtime.journal.queue_capacity, 32);
    assert_eq!(config.runtime.journal.checkpoint_timeout_ms, 5_000);
    assert!(config.validate().is_ok());
}

#[test]
fn journal_queue_and_timeout_fail_closed() {
    let mut config = Config::default();
    config.runtime.journal.queue_capacity = 0;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ZeroRuntimeValue(
            "runtime.journal.queue_capacity"
        ))
    );
    config.runtime.journal.queue_capacity = 1;
    config.runtime.journal.checkpoint_timeout_ms = 0;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ZeroRuntimeValue(
            "runtime.journal.checkpoint_timeout_ms"
        ))
    );
}

#[test]
fn telemetry_limits_and_policy_percentage_fail_closed() {
    let mut config = Config::default();
    config.telemetry.sample_interval_ms = 0;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ZeroTelemetryValue(
            "telemetry.sample_interval_ms"
        ))
    );

    config.telemetry.sample_interval_ms = 1;
    config.telemetry.max_samples_in_memory = 0;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ZeroTelemetryValue(
            "telemetry.max_samples_in_memory"
        ))
    );

    config.telemetry.max_samples_in_memory = 1;
    config.telemetry.max_file_size_mb = 0;
    assert_eq!(
        config.validate(),
        Err(ConfigError::ZeroTelemetryValue(
            "telemetry.max_file_size_mb"
        ))
    );

    config.telemetry.max_file_size_mb = 1;
    config.policy.budget.max_game_protection_percent = 0;
    assert_eq!(
        config.validate(),
        Err(ConfigError::InvalidGameProtectionPercent)
    );
}

#[test]
fn journal_retention_defaults_are_bounded_and_invalid_order_is_rejected() {
    let mut config = Config::default();
    assert!(config.journal.retention.enabled);
    assert_eq!(config.journal.retention.max_checkpoints, 2_048);
    assert_eq!(config.journal.retention.keep_recent_checkpoints, 64);
    config.journal.retention.keep_recent_checkpoints =
        config.journal.retention.compact_after_checkpoints;
    assert_eq!(
        config.validate(),
        Err(ConfigError::InvalidJournalRetention(
            "keep_recent < compact_after <= max_checkpoints is required"
        ))
    );
}

#[test]
fn memory_low_is_disabled_and_simulated_by_default_with_valid_bounds() {
    let mut config = Config::default();
    assert!(!config.memory_protection.enabled);
    assert_eq!(
        config.memory_protection.mode,
        MemoryProtectionMode::Simulate
    );
    assert!(!config.memory_protection.experimental.allow_memory_low_write);
    config.memory_protection.maximum_low_mb = 1;
    assert_eq!(
        config.validate(),
        Err(ConfigError::InvalidMemoryProtection(
            "invalid bounds or zero interval"
        ))
    );
}

use std::time::Duration;

use fenrir::{
    config::Config,
    domain::{
        metrics::{MemoryMetrics, MemoryPressure, PressureLine, SystemMetrics},
        policy::{PolicyEngine, PressureState},
        process::{ProcessIdentity, ProcessMetrics},
    },
};

#[test]
fn combines_signals_before_entering_critical() {
    let mut engine = PolicyEngine::new(Config::default());
    let system = system_metrics(10.0, 80.0, Some(16.0), Some(1.0));

    let decision = engine.evaluate(Duration::ZERO, &system, &process_metrics(500));

    assert_eq!(decision.state, PressureState::Critical);
}

#[test]
fn enters_emergency_only_with_correlated_severe_pressure() {
    let mut engine = PolicyEngine::new(Config::default());
    let memory_only = system_metrics(5.0, 10.0, Some(1.0), Some(0.0));
    let emergency = system_metrics(5.0, 95.0, Some(20.0), Some(6.0));

    let first = engine.evaluate(Duration::ZERO, &memory_only, &process_metrics(500));
    let second = engine.evaluate(Duration::from_secs(1), &emergency, &process_metrics(500));

    assert_eq!(first.state, PressureState::Normal);
    assert_eq!(second.state, PressureState::Emergency);
}

#[test]
fn sustained_single_signal_eventually_becomes_elevated() {
    let mut engine = PolicyEngine::new(Config::default());
    let low_memory = system_metrics(19.0, 0.0, Some(0.0), Some(0.0));

    let initial = engine.evaluate(Duration::ZERO, &low_memory, &process_metrics(500));
    let early = engine.evaluate(Duration::from_secs(4), &low_memory, &process_metrics(500));
    let sustained = engine.evaluate(Duration::from_secs(5), &low_memory, &process_metrics(500));

    assert_eq!(initial.state, PressureState::Normal);
    assert_eq!(early.state, PressureState::Normal);
    assert_eq!(sustained.state, PressureState::Elevated);
}

#[test]
fn recovery_window_prevents_rapid_return_to_normal() {
    let mut engine = PolicyEngine::new(Config::default());
    let critical = system_metrics(10.0, 80.0, Some(16.0), Some(1.0));
    let healthy = system_metrics(50.0, 10.0, Some(0.0), Some(0.0));

    assert_eq!(
        engine
            .evaluate(Duration::ZERO, &critical, &process_metrics(500))
            .state,
        PressureState::Critical
    );
    assert_eq!(
        engine
            .evaluate(Duration::from_secs(1), &healthy, &process_metrics(500))
            .state,
        PressureState::Recovering
    );
    assert_eq!(
        engine
            .evaluate(Duration::from_secs(15), &healthy, &process_metrics(500))
            .state,
        PressureState::Recovering
    );
    assert_eq!(
        engine
            .evaluate(Duration::from_secs(16), &healthy, &process_metrics(500))
            .state,
        PressureState::Normal
    );
}

#[test]
fn renewed_pressure_during_recovery_does_not_oscillate_to_normal() {
    let mut engine = PolicyEngine::new(Config::default());
    let elevated = system_metrics(19.0, 10.0, Some(6.0), Some(0.0));
    let healthy = system_metrics(50.0, 10.0, Some(0.0), Some(0.0));

    assert_eq!(
        engine
            .evaluate(Duration::ZERO, &elevated, &process_metrics(500))
            .state,
        PressureState::Elevated
    );
    assert_eq!(
        engine
            .evaluate(Duration::from_secs(1), &healthy, &process_metrics(500))
            .state,
        PressureState::Recovering
    );
    assert_eq!(
        engine
            .evaluate(Duration::from_secs(2), &elevated, &process_metrics(500))
            .state,
        PressureState::Elevated
    );
}

#[test]
fn game_growth_is_a_companion_signal() {
    let mut engine = PolicyEngine::new(Config::default());
    let constrained = system_metrics(10.0, 0.0, Some(0.0), Some(0.0));

    engine.evaluate(Duration::ZERO, &constrained, &process_metrics(100));
    let decision = engine.evaluate(Duration::from_secs(60), &constrained, &process_metrics(400));

    assert_eq!(decision.state, PressureState::Critical);
    assert_eq!(decision.signals.game_growth_mib_per_minute, 300.0);
}

#[test]
fn policy_still_operates_when_psi_is_unavailable() {
    let mut engine = PolicyEngine::new(Config::default());
    let mut system = system_metrics(10.0, 80.0, None, None);
    system.pressure = None;

    let decision = engine.evaluate(Duration::ZERO, &system, &process_metrics(500));

    assert_eq!(decision.state, PressureState::Critical);
}

#[test]
fn calculates_signed_metric_rates_without_single_signal_emergency() {
    let mut engine = PolicyEngine::new(Config::default());
    let first_system = system_metrics(50.0, 10.0, Some(1.0), Some(0.0));
    let second_system = system_metrics(40.0, 20.0, Some(1.0), Some(0.0));
    engine.evaluate(Duration::ZERO, &first_system, &process_metrics(100));

    let decision = engine.evaluate(
        Duration::from_secs(2),
        &second_system,
        &process_metrics(200),
    );

    assert_eq!(
        decision.signals.rates.memory_growth_bytes_per_second,
        50 * 1024 * 1024
    );
    assert!(decision.signals.rates.available_memory_change_per_second < 0);
    assert!(decision.signals.rates.swap_growth_bytes_per_second > 0);
    assert_ne!(decision.state, PressureState::Emergency);
}

#[test]
fn protection_recommendations_are_simulated_values_only() {
    let mut engine = PolicyEngine::new(Config::default());
    let critical = system_metrics(10.0, 80.0, Some(16.0), Some(1.0));
    let decision = engine.evaluate(Duration::ZERO, &critical, &process_metrics(500));

    assert!(decision
        .recommendations
        .iter()
        .any(|recommendation| matches!(
            recommendation,
            fenrir::domain::policy::PolicyRecommendation::ProtectGameMemory { suggested_bytes }
                if *suggested_bytes > 0
        )));
}

fn system_metrics(
    available_percent: f64,
    swap_used_percent: f64,
    psi_some: Option<f64>,
    psi_full: Option<f64>,
) -> SystemMetrics {
    let total = 10_000_u64;
    let swap_total = 10_000_u64;
    let pressure = psi_some.map(|some| MemoryPressure {
        some: pressure_line(some),
        full: psi_full.map(pressure_line),
    });
    SystemMetrics {
        memory: MemoryMetrics {
            total_bytes: total,
            available_bytes: (total as f64 * available_percent / 100.0) as u64,
            swap_total_bytes: swap_total,
            swap_used_bytes: (swap_total as f64 * swap_used_percent / 100.0) as u64,
        },
        pressure,
    }
}

fn pressure_line(avg10: f64) -> PressureLine {
    PressureLine {
        avg10,
        avg60: avg10,
        avg300: avg10,
        total_micros: 0,
    }
}

fn process_metrics(tree_rss_mib: u64) -> ProcessMetrics {
    ProcessMetrics {
        identity: ProcessIdentity {
            pid: 42,
            start_time_ticks: 1,
            uid: 1000,
        },
        command: "game".to_owned(),
        rss_bytes: tree_rss_mib * 1024 * 1024,
        tree_rss_bytes: tree_rss_mib * 1024 * 1024,
        descendant_pids: Vec::new(),
    }
}

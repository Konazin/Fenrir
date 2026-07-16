use std::time::Duration;

use crate::{
    config::Config,
    domain::{
        metrics::SystemMetrics,
        process::{ProcessIdentity, ProcessMetrics},
        runtime::RuntimeMetricsSnapshot,
        telemetry::{estimate_memory_budget, MetricRates},
    },
};

const ELEVATED_GROWTH_MIB_PER_MINUTE: f64 = 64.0;
const CRITICAL_GROWTH_MIB_PER_MINUTE: f64 = 256.0;
const ISOLATED_SIGNAL_SUSTAIN_SECONDS: u64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureState {
    Normal,
    Elevated,
    Critical,
    Emergency,
    Recovering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyRecommendation {
    ContinueMonitoring,
    IncreaseSampling,
    ProtectGameMemory { suggested_bytes: u64 },
    ReserveSystemMemory { suggested_bytes: u64 },
    WarnImminentOom,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PressureSignals {
    pub available_percent: f64,
    pub swap_used_percent: f64,
    pub psi_some_avg10: Option<f64>,
    pub psi_full_avg10: Option<f64>,
    pub game_growth_mib_per_minute: f64,
    pub rates: MetricRates,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PolicyDecision {
    pub previous_state: PressureState,
    pub state: PressureState,
    pub observed_level: PressureState,
    pub signals: PressureSignals,
    pub reasons: Vec<String>,
    pub recommendations: Vec<PolicyRecommendation>,
}

#[derive(Debug, Clone)]
pub struct PolicyEngine {
    config: Config,
    state: PressureState,
    pressure_started_at: Option<Duration>,
    recovery_started_at: Option<Duration>,
    previous_game_sample: Option<(Duration, u64)>,
    previous_system_sample: Option<(Duration, u64, u64)>,
    previous_major_fault_sample: Option<(Duration, u64)>,
}

impl PolicyEngine {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            state: PressureState::Normal,
            pressure_started_at: None,
            recovery_started_at: None,
            previous_game_sample: None,
            previous_system_sample: None,
            previous_major_fault_sample: None,
        }
    }

    pub fn state(&self) -> PressureState {
        self.state
    }

    pub fn evaluate(
        &mut self,
        elapsed: Duration,
        system: &SystemMetrics,
        process: &ProcessMetrics,
    ) -> PolicyDecision {
        let signals = self.signals(elapsed, system, process);
        let mut reasons = self.reasons(&signals);
        let any_pressure = !reasons.is_empty();

        if any_pressure {
            self.pressure_started_at.get_or_insert(elapsed);
        } else {
            self.pressure_started_at = None;
        }

        let sustained_for = self
            .pressure_started_at
            .map(|start| elapsed.saturating_sub(start))
            .unwrap_or_default();
        let observed_level = self.classify(&signals, sustained_for);
        if observed_level == PressureState::Elevated
            && sustained_for >= Duration::from_secs(ISOLATED_SIGNAL_SUSTAIN_SECONDS)
        {
            reasons.push(format!(
                "pressure signal persisted for {}s",
                sustained_for.as_secs()
            ));
        }

        let previous_state = self.state;
        self.transition(observed_level, elapsed);
        let recommendations = recommendations_for(
            self.state,
            &self.config,
            system.memory.total_bytes,
            system.memory.available_bytes,
            system.memory.swap_used_bytes,
            process.tree_rss_bytes,
        );

        PolicyDecision {
            previous_state,
            state: self.state,
            observed_level,
            signals,
            reasons,
            recommendations,
        }
    }

    pub fn evaluate_runtime(
        &mut self,
        elapsed: Duration,
        snapshot: &RuntimeMetricsSnapshot,
        root: &ProcessIdentity,
    ) -> PolicyDecision {
        let rss = snapshot
            .cgroup
            .as_ref()
            .map(|metrics| metrics.current_bytes)
            .unwrap_or_default();
        let process = ProcessMetrics {
            identity: root.clone(),
            command: String::new(),
            rss_bytes: rss,
            tree_rss_bytes: rss,
            descendant_pids: snapshot
                .membership
                .processes
                .iter()
                .filter_map(|identity| (identity.pid != root.pid).then_some(identity.pid))
                .collect(),
        };
        let mut decision = self.evaluate(elapsed, &snapshot.system, &process);
        if let Some(current_faults) = snapshot
            .cgroup
            .as_ref()
            .and_then(|metrics| metrics.stat.pgmajfault)
        {
            decision.signals.rates.major_faults_per_second = self
                .previous_major_fault_sample
                .map(|(previous_at, previous)| {
                    rate_u64(
                        current_faults,
                        previous,
                        elapsed.saturating_sub(previous_at),
                    ) as f64
                })
                .unwrap_or_default();
            self.previous_major_fault_sample = Some((elapsed, current_faults));
        }
        let cgroup_psi_some = snapshot
            .cgroup
            .as_ref()
            .and_then(|metrics| metrics.pressure.as_ref())
            .map(|pressure| pressure.some.avg10);
        let sudden_available_drop =
            decision.signals.rates.available_memory_change_per_second <= -(512 * 1_048_576_i64);
        let rapid_cgroup_growth =
            decision.signals.rates.memory_growth_bytes_per_second >= 256 * 1_048_576_i64;
        let forced =
            if snapshot.event_deltas.oom_kill > 0 || snapshot.event_deltas.oom_group_kill > 0 {
                decision
                    .reasons
                    .push("cgroup reported a new OOM kill".to_owned());
                Some(PressureState::Emergency)
            } else if snapshot.event_deltas.oom > 0 {
                decision
                    .reasons
                    .push("cgroup reported a new OOM event".to_owned());
                Some(PressureState::Critical)
            } else if (sudden_available_drop || rapid_cgroup_growth)
                && (decision
                    .signals
                    .psi_some_avg10
                    .is_some_and(|value| value > 0.0)
                    || cgroup_psi_some.is_some_and(|value| value > 0.0))
            {
                decision
                    .reasons
                    .push("rapid memory-rate change correlated with PSI".to_owned());
                Some(PressureState::Critical)
            } else if !snapshot.collection_health.healthy || snapshot.backlog.rescan_required {
                decision
                    .reasons
                    .push("runtime collection is degraded or backlogged".to_owned());
                Some(PressureState::Elevated)
            } else {
                None
            };
        if let Some(forced) = forced {
            let previous = self.state;
            if severity(forced) > severity(self.state) {
                self.state = forced;
            }
            decision.previous_state = previous;
            decision.state = self.state;
            if severity(forced) > severity(decision.observed_level) {
                decision.observed_level = forced;
            }
            decision.recommendations = recommendations_for(
                self.state,
                &self.config,
                snapshot.system.memory.total_bytes,
                snapshot.system.memory.available_bytes,
                snapshot.system.memory.swap_used_bytes,
                rss,
            );
        }
        decision
    }

    fn signals(
        &mut self,
        elapsed: Duration,
        system: &SystemMetrics,
        process: &ProcessMetrics,
    ) -> PressureSignals {
        let previous_game = self.previous_game_sample;
        let growth = previous_game
            .and_then(|(previous_at, previous_rss)| {
                let seconds = elapsed.saturating_sub(previous_at).as_secs_f64();
                (seconds > 0.0).then(|| {
                    let growth_bytes = process.tree_rss_bytes.saturating_sub(previous_rss);
                    growth_bytes as f64 / (1024.0 * 1024.0) / seconds * 60.0
                })
            })
            .unwrap_or(0.0);
        let rates = self
            .previous_system_sample
            .map(|(previous_at, available, swap)| {
                let duration = elapsed.saturating_sub(previous_at);
                MetricRates {
                    memory_growth_bytes_per_second: rate_u64(
                        process.tree_rss_bytes,
                        previous_game
                            .map(|(_, previous)| previous)
                            .unwrap_or(process.tree_rss_bytes),
                        duration,
                    ),
                    available_memory_change_per_second: rate_u64(
                        system.memory.available_bytes,
                        available,
                        duration,
                    ),
                    swap_growth_bytes_per_second: rate_u64(
                        system.memory.swap_used_bytes,
                        swap,
                        duration,
                    ),
                    major_faults_per_second: 0.0,
                }
            })
            .unwrap_or_default();
        self.previous_game_sample = Some((elapsed, process.tree_rss_bytes));
        self.previous_system_sample = Some((
            elapsed,
            system.memory.available_bytes,
            system.memory.swap_used_bytes,
        ));

        PressureSignals {
            available_percent: system.memory.available_percent(),
            swap_used_percent: system.memory.swap_used_percent(),
            psi_some_avg10: system.pressure.as_ref().map(|psi| psi.some.avg10),
            psi_full_avg10: system
                .pressure
                .as_ref()
                .and_then(|psi| psi.full.as_ref().map(|full| full.avg10)),
            game_growth_mib_per_minute: growth,
            rates,
        }
    }

    fn reasons(&self, signals: &PressureSignals) -> Vec<String> {
        let mut reasons = Vec::new();
        if signals.available_percent <= self.config.memory.elevated_available_percent {
            reasons.push(format!(
                "available memory is {:.1}%",
                signals.available_percent
            ));
        }
        if signals.swap_used_percent >= self.config.swap.critical_used_percent {
            reasons.push(format!("swap usage is {:.1}%", signals.swap_used_percent));
        }
        if signals
            .psi_some_avg10
            .is_some_and(|value| value >= self.config.psi.elevated_some_avg10)
        {
            reasons.push(format!(
                "memory PSI some avg10 is {:.2}",
                signals.psi_some_avg10.unwrap_or_default()
            ));
        }
        if signals
            .psi_full_avg10
            .is_some_and(|value| value >= self.config.psi.emergency_full_avg10)
        {
            reasons.push(format!(
                "memory PSI full avg10 is {:.2}",
                signals.psi_full_avg10.unwrap_or_default()
            ));
        }
        if signals.game_growth_mib_per_minute >= ELEVATED_GROWTH_MIB_PER_MINUTE {
            reasons.push(format!(
                "game tree RSS is growing at {:.1} MiB/min",
                signals.game_growth_mib_per_minute
            ));
        }
        reasons
    }

    fn classify(&self, signals: &PressureSignals, sustained_for: Duration) -> PressureState {
        let memory_elevated =
            signals.available_percent <= self.config.memory.elevated_available_percent;
        let memory_critical =
            signals.available_percent <= self.config.memory.critical_available_percent;
        let memory_emergency =
            signals.available_percent <= self.config.memory.emergency_available_percent;
        let swap_critical = signals.swap_used_percent >= self.config.swap.critical_used_percent;
        let swap_emergency = signals.swap_used_percent >= self.config.swap.emergency_used_percent;
        let psi_elevated = signals
            .psi_some_avg10
            .is_some_and(|value| value >= self.config.psi.elevated_some_avg10);
        let psi_critical = signals
            .psi_some_avg10
            .is_some_and(|value| value >= self.config.psi.critical_some_avg10);
        let psi_full_emergency = signals
            .psi_full_avg10
            .is_some_and(|value| value >= self.config.psi.emergency_full_avg10);
        let growth_elevated = signals.game_growth_mib_per_minute >= ELEVATED_GROWTH_MIB_PER_MINUTE;
        let growth_critical = signals.game_growth_mib_per_minute >= CRITICAL_GROWTH_MIB_PER_MINUTE;

        if (memory_emergency && (swap_emergency || psi_full_emergency || psi_critical))
            || (swap_emergency && psi_full_emergency)
        {
            PressureState::Emergency
        } else if (memory_critical && (swap_critical || psi_critical || growth_critical))
            || (swap_critical && psi_critical)
        {
            PressureState::Critical
        } else {
            let elevated_evidence = [
                memory_elevated,
                swap_critical,
                psi_elevated,
                growth_elevated,
            ]
            .into_iter()
            .filter(|present| *present)
            .count();
            if elevated_evidence >= 2
                || (elevated_evidence == 1
                    && sustained_for >= Duration::from_secs(ISOLATED_SIGNAL_SUSTAIN_SECONDS))
            {
                PressureState::Elevated
            } else {
                PressureState::Normal
            }
        }
    }

    fn transition(&mut self, observed: PressureState, elapsed: Duration) {
        match self.state {
            PressureState::Normal => {
                if observed != PressureState::Normal {
                    self.state = observed;
                }
            }
            PressureState::Elevated | PressureState::Critical | PressureState::Emergency => {
                if severity(observed) >= severity(self.state) {
                    self.state = observed;
                } else {
                    self.state = PressureState::Recovering;
                    self.recovery_started_at = Some(elapsed);
                }
            }
            PressureState::Recovering => {
                if observed != PressureState::Normal {
                    self.state = observed;
                    self.recovery_started_at = None;
                } else if self.recovery_started_at.is_some_and(|started| {
                    elapsed.saturating_sub(started)
                        >= Duration::from_secs(self.config.recovery_window_seconds)
                }) {
                    self.state = PressureState::Normal;
                    self.recovery_started_at = None;
                }
            }
        }
    }
}

fn severity(state: PressureState) -> u8 {
    match state {
        PressureState::Normal => 0,
        PressureState::Recovering => 1,
        PressureState::Elevated => 2,
        PressureState::Critical => 3,
        PressureState::Emergency => 4,
    }
}

fn recommendations_for(
    state: PressureState,
    config: &Config,
    total: u64,
    available: u64,
    swap_used: u64,
    game_current: u64,
) -> Vec<PolicyRecommendation> {
    let outside_current = total.saturating_sub(available).saturating_sub(game_current);
    let budget = estimate_memory_budget(
        &config.policy.budget,
        total,
        available,
        swap_used,
        game_current,
        outside_current,
        false,
    );
    match state {
        PressureState::Normal => vec![PolicyRecommendation::ContinueMonitoring],
        PressureState::Elevated => vec![PolicyRecommendation::IncreaseSampling],
        PressureState::Critical => vec![
            PolicyRecommendation::IncreaseSampling,
            PolicyRecommendation::ProtectGameMemory {
                suggested_bytes: budget.suggested_game_protection_bytes,
            },
            PolicyRecommendation::ReserveSystemMemory {
                suggested_bytes: budget
                    .reserved_system_bytes
                    .saturating_add(budget.reserved_desktop_bytes)
                    .saturating_add(budget.safety_margin_bytes),
            },
        ],
        PressureState::Emergency => vec![
            PolicyRecommendation::IncreaseSampling,
            PolicyRecommendation::WarnImminentOom,
        ],
        PressureState::Recovering => vec![PolicyRecommendation::ContinueMonitoring],
    }
}

fn rate_u64(current: u64, previous: u64, duration: Duration) -> i64 {
    let seconds = duration.as_secs_f64();
    if seconds <= 0.0 {
        return 0;
    }
    let delta = i128::from(current) - i128::from(previous);
    let rate = delta as f64 / seconds;
    rate.clamp(i64::MIN as f64, i64::MAX as f64) as i64
}

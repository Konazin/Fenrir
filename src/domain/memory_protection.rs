use crate::{
    config::MemoryProtectionConfig,
    domain::{policy::PressureState, telemetry::MetricRates},
};

const MIB: u64 = 1_048_576;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryProtectionPlan {
    pub current_low_bytes: u64,
    pub original_low_bytes: u64,
    pub suggested_low_bytes: u64,
    pub maximum_allowed_bytes: u64,
    pub game_current_bytes: u64,
    pub system_reserve_bytes: u64,
    pub desktop_reserve_bytes: u64,
    pub safety_margin_bytes: u64,
    pub applicable: bool,
    pub reason: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryProtectionRecommendation {
    NoChange,
    IncreaseLow { target_bytes: u64 },
    DecreaseLow { target_bytes: u64 },
    RestoreOriginal,
    Refuse { reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryProtectionInputs {
    pub total_ram_bytes: u64,
    pub mem_available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub current_low_bytes: u64,
    pub original_low_bytes: u64,
    pub game_current_bytes: u64,
    pub memory_outside_cgroup_bytes: u64,
    pub global_psi_some_avg10: Option<f64>,
    pub cgroup_psi_some_avg10: Option<f64>,
    pub rates: MetricRates,
    pub integrated_gpu: bool,
    pub state: PressureState,
    pub telemetry_healthy: bool,
    pub seconds_since_adjustment: Option<u64>,
    pub recovery_stable: bool,
}

pub fn build_memory_protection_plan(
    config: &MemoryProtectionConfig,
    inputs: &MemoryProtectionInputs,
) -> (MemoryProtectionPlan, MemoryProtectionRecommendation) {
    let system = config.system_reserve_mb.saturating_mul(MIB);
    let desktop = config.desktop_reserve_mb.saturating_mul(MIB);
    let safety = config.safety_margin_mb.saturating_mul(MIB);
    let configured_max = config.maximum_low_mb.saturating_mul(MIB);
    let percent_max = inputs
        .total_ram_bytes
        .saturating_mul(u64::from(config.max_percent_of_total_ram))
        / 100;
    let igpu_reserve = if inputs.integrated_gpu {
        (inputs.total_ram_bytes / 20).min(512 * MIB)
    } else {
        0
    };
    let swap_reserve = if inputs.swap_total_bytes > 0
        && inputs.swap_used_bytes.saturating_mul(100) / inputs.swap_total_bytes >= 70
    {
        256 * MIB
    } else {
        0
    };
    let fixed_reserves = system
        .saturating_add(desktop)
        .saturating_add(safety)
        .saturating_add(igpu_reserve)
        .saturating_add(swap_reserve);
    let observed_budget = inputs
        .total_ram_bytes
        .saturating_sub(inputs.memory_outside_cgroup_bytes)
        .saturating_sub(fixed_reserves);
    let maximum = configured_max.min(percent_max).min(observed_budget);
    let step = config.adjustment_step_mb.saturating_mul(MIB);
    let minimum = config.minimum_low_mb.saturating_mul(MIB);
    let desired = round_up(inputs.game_current_bytes.max(minimum), step).min(maximum);
    let signal_count = [
        inputs
            .global_psi_some_avg10
            .is_some_and(|value| value > 0.0),
        inputs
            .cgroup_psi_some_avg10
            .is_some_and(|value| value > 0.0),
        inputs.rates.memory_growth_bytes_per_second > 0,
        inputs.rates.major_faults_per_second > 0.0,
        inputs.mem_available_bytes < fixed_reserves,
        inputs.swap_used_bytes > 0,
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    let mut warnings = Vec::new();
    if inputs.integrated_gpu {
        warnings.push(format!("iGPU reserve included: {igpu_reserve} bytes"));
    }
    if swap_reserve > 0 {
        warnings.push(format!(
            "swap pressure reserve included: {swap_reserve} bytes"
        ));
    }
    if !inputs.telemetry_healthy {
        warnings.push("essential telemetry is degraded".to_owned());
    }

    let (suggested, applicable, reason, recommendation) = match inputs.state {
        PressureState::Normal => {
            if inputs.current_low_bytes != inputs.original_low_bytes {
                (
                    inputs.original_low_bytes,
                    true,
                    "normal state restores the original protection".to_owned(),
                    MemoryProtectionRecommendation::RestoreOriginal,
                )
            } else {
                (
                    inputs.current_low_bytes,
                    false,
                    "normal state requires no adjustment".to_owned(),
                    MemoryProtectionRecommendation::NoChange,
                )
            }
        }
        PressureState::Elevated => (
            inputs.current_low_bytes,
            false,
            "elevated state is monitored without changing memory.low".to_owned(),
            MemoryProtectionRecommendation::NoChange,
        ),
        PressureState::Emergency => refuse(
            inputs.current_low_bytes,
            "emergency state prioritizes system survival and refuses an increase",
        ),
        PressureState::Recovering => {
            if !inputs.recovery_stable {
                (
                    inputs.current_low_bytes,
                    false,
                    "recovery stability window has not elapsed".to_owned(),
                    MemoryProtectionRecommendation::NoChange,
                )
            } else if inputs.current_low_bytes <= inputs.original_low_bytes {
                (
                    inputs.original_low_bytes,
                    false,
                    "original protection is already restored".to_owned(),
                    MemoryProtectionRecommendation::NoChange,
                )
            } else {
                let target = inputs
                    .current_low_bytes
                    .saturating_sub(step)
                    .max(inputs.original_low_bytes);
                (
                    target,
                    true,
                    "stable recovery reduces protection gradually".to_owned(),
                    if target == inputs.original_low_bytes {
                        MemoryProtectionRecommendation::RestoreOriginal
                    } else {
                        MemoryProtectionRecommendation::DecreaseLow {
                            target_bytes: target,
                        }
                    },
                )
            }
        }
        PressureState::Critical => {
            if !inputs.telemetry_healthy {
                refuse(inputs.current_low_bytes, "essential telemetry is degraded")
            } else if signal_count < 2 {
                refuse(
                    inputs.current_low_bytes,
                    "critical policy state lacks two corroborating signals",
                )
            } else if maximum < minimum || desired < minimum {
                refuse(
                    inputs.current_low_bytes,
                    "memory budget cannot preserve configured system reserves",
                )
            } else if inputs
                .seconds_since_adjustment
                .is_some_and(|seconds| seconds < config.minimum_adjustment_interval_seconds)
            {
                refuse(
                    inputs.current_low_bytes,
                    "memory.low adjustment is rate limited",
                )
            } else {
                let target = desired.min(inputs.current_low_bytes.saturating_add(step));
                if target <= inputs.current_low_bytes {
                    (
                        inputs.current_low_bytes,
                        false,
                        "current memory.low already meets the bounded plan".to_owned(),
                        MemoryProtectionRecommendation::NoChange,
                    )
                } else {
                    (
                        target,
                        true,
                        "critical pressure has corroborating signals and a safe bounded budget"
                            .to_owned(),
                        MemoryProtectionRecommendation::IncreaseLow {
                            target_bytes: target,
                        },
                    )
                }
            }
        }
    };

    (
        MemoryProtectionPlan {
            current_low_bytes: inputs.current_low_bytes,
            original_low_bytes: inputs.original_low_bytes,
            suggested_low_bytes: suggested,
            maximum_allowed_bytes: maximum,
            game_current_bytes: inputs.game_current_bytes,
            system_reserve_bytes: system,
            desktop_reserve_bytes: desktop,
            safety_margin_bytes: safety,
            applicable,
            reason,
            warnings,
        },
        recommendation,
    )
}

fn refuse(current: u64, reason: &str) -> (u64, bool, String, MemoryProtectionRecommendation) {
    (
        current,
        false,
        reason.to_owned(),
        MemoryProtectionRecommendation::Refuse {
            reason: reason.to_owned(),
        },
    )
}

fn round_up(value: u64, step: u64) -> u64 {
    (value.saturating_add(step.saturating_sub(1)) / step).saturating_mul(step)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> MemoryProtectionInputs {
        MemoryProtectionInputs {
            total_ram_bytes: 8 * 1024 * MIB,
            mem_available_bytes: 1024 * MIB,
            swap_total_bytes: 2 * 1024 * MIB,
            swap_used_bytes: 512 * MIB,
            current_low_bytes: 0,
            original_low_bytes: 0,
            game_current_bytes: 1024 * MIB,
            memory_outside_cgroup_bytes: 2 * 1024 * MIB,
            global_psi_some_avg10: Some(3.0),
            cgroup_psi_some_avg10: Some(2.0),
            rates: MetricRates {
                memory_growth_bytes_per_second: 1,
                ..MetricRates::default()
            },
            integrated_gpu: false,
            state: PressureState::Critical,
            telemetry_healthy: true,
            seconds_since_adjustment: None,
            recovery_stable: false,
        }
    }

    #[test]
    fn critical_plan_is_bounded_and_stepped() {
        let (plan, recommendation) =
            build_memory_protection_plan(&MemoryProtectionConfig::default(), &inputs());
        assert!(plan.applicable);
        assert_eq!(plan.suggested_low_bytes, 256 * MIB);
        assert!(matches!(
            recommendation,
            MemoryProtectionRecommendation::IncreaseLow { .. }
        ));
        assert!(plan.suggested_low_bytes <= plan.maximum_allowed_bytes);
    }

    #[test]
    fn degraded_single_signal_and_emergency_refuse() {
        let mut value = inputs();
        value.telemetry_healthy = false;
        assert!(
            !build_memory_protection_plan(&MemoryProtectionConfig::default(), &value)
                .0
                .applicable
        );
        value.telemetry_healthy = true;
        value.global_psi_some_avg10 = None;
        value.cgroup_psi_some_avg10 = None;
        value.rates = MetricRates::default();
        value.swap_used_bytes = 0;
        value.mem_available_bytes = 4 * 1024 * MIB;
        assert!(
            !build_memory_protection_plan(&MemoryProtectionConfig::default(), &value)
                .0
                .applicable
        );
        value.state = PressureState::Emergency;
        assert!(
            !build_memory_protection_plan(&MemoryProtectionConfig::default(), &value)
                .0
                .applicable
        );
    }

    #[test]
    fn igpu_budget_rate_limit_and_recovery_hysteresis_are_safe() {
        let config = MemoryProtectionConfig::default();
        let mut value = inputs();
        value.integrated_gpu = true;
        let plan = build_memory_protection_plan(&config, &value).0;
        assert!(plan.warnings.iter().any(|warning| warning.contains("iGPU")));
        value.seconds_since_adjustment = Some(1);
        assert!(!build_memory_protection_plan(&config, &value).0.applicable);
        value.state = PressureState::Recovering;
        value.current_low_bytes = 512 * MIB;
        assert!(!build_memory_protection_plan(&config, &value).0.applicable);
        value.recovery_stable = true;
        assert_eq!(
            build_memory_protection_plan(&config, &value)
                .0
                .suggested_low_bytes,
            256 * MIB
        );
    }

    #[test]
    fn insufficient_budget_refuses() {
        let mut value = inputs();
        value.memory_outside_cgroup_bytes = value.total_ram_bytes;
        assert!(
            !build_memory_protection_plan(&MemoryProtectionConfig::default(), &value)
                .0
                .applicable
        );
    }
}

use std::collections::HashMap;

use anyhow::{bail, Context, Result};

use crate::{
    config::PolicyBudgetConfig,
    domain::{policy::PressureState, runtime::MemoryEventDeltas},
};

pub const TELEMETRY_VERSION: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricSource {
    Cgroup,
    Procfs,
    GlobalPsi,
    Fallback,
    Unavailable,
}

impl MetricSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cgroup => "cgroup",
            Self::Procfs => "procfs",
            Self::GlobalPsi => "global-psi",
            Self::Fallback => "fallback",
            Self::Unavailable => "unavailable",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "cgroup" => Ok(Self::Cgroup),
            "procfs" => Ok(Self::Procfs),
            "global-psi" => Ok(Self::GlobalPsi),
            "fallback" => Ok(Self::Fallback),
            "unavailable" => Ok(Self::Unavailable),
            _ => bail!("unknown metric source {value}"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MetricRates {
    pub memory_growth_bytes_per_second: i64,
    pub available_memory_change_per_second: i64,
    pub swap_growth_bytes_per_second: i64,
    pub major_faults_per_second: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TelemetrySample {
    pub target_pid: u32,
    pub target_start_time_ticks: u64,
    pub target_uid: u32,
    pub timestamp_unix_ms: u64,
    pub elapsed_ms: u64,
    pub state: PressureState,
    pub memory_total_bytes: u64,
    pub memory_available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub global_psi_some_avg10: Option<f64>,
    pub global_psi_full_avg10: Option<f64>,
    pub cgroup_current_bytes: Option<u64>,
    pub cgroup_peak_bytes: Option<u64>,
    pub cgroup_psi_some_avg10: Option<f64>,
    pub cgroup_psi_full_avg10: Option<f64>,
    pub cgroup_pgmajfault: Option<u64>,
    pub auxiliary_tree_rss_bytes: u64,
    pub membership_count: usize,
    pub event_deltas: MemoryEventDeltas,
    pub backlog_max: usize,
    pub scan_duration_ms: u64,
    pub collection_failures: u64,
    pub fenrir_rss_bytes: u64,
    pub fenrir_cpu_percent: f64,
    pub open_files: usize,
    pub event_queue_len: usize,
    pub mutation_queue_len: usize,
    pub coalesced_events: u64,
    pub journal_write_duration_ms: u64,
    pub integrated_gpu_hint: bool,
    pub memory_source: MetricSource,
    pub membership_source: MetricSource,
    pub psi_source: MetricSource,
    pub rates: MetricRates,
}

impl TelemetrySample {
    pub fn to_line(&self) -> String {
        format!(
            "v={} pid={} start={} uid={} ts={} elapsed={} state={} mem_total={} mem_available={} swap_total={} swap_used={} psi_some={} psi_full={} cg_current={} cg_peak={} cg_psi_some={} cg_psi_full={} cg_pgmajfault={} tree_rss={} members={} oom={} oom_kill={} oom_group_kill={} backlog={} scan_ms={} failures={} self_rss={} self_cpu={:.6} open_files={} event_q={} mutation_q={} coalesced={} journal_ms={} igpu={} memory_source={} membership_source={} psi_source={} rate_memory={} rate_available={} rate_swap={} rate_pgmajfault={:.6}",
            TELEMETRY_VERSION,
            self.target_pid,
            self.target_start_time_ticks,
            self.target_uid,
            self.timestamp_unix_ms,
            self.elapsed_ms,
            state_name(self.state),
            self.memory_total_bytes,
            self.memory_available_bytes,
            self.swap_total_bytes,
            self.swap_used_bytes,
            option_f64(self.global_psi_some_avg10),
            option_f64(self.global_psi_full_avg10),
            option_u64(self.cgroup_current_bytes),
            option_u64(self.cgroup_peak_bytes),
            option_f64(self.cgroup_psi_some_avg10),
            option_f64(self.cgroup_psi_full_avg10),
            option_u64(self.cgroup_pgmajfault),
            self.auxiliary_tree_rss_bytes,
            self.membership_count,
            self.event_deltas.oom,
            self.event_deltas.oom_kill,
            self.event_deltas.oom_group_kill,
            self.backlog_max,
            self.scan_duration_ms,
            self.collection_failures,
            self.fenrir_rss_bytes,
            self.fenrir_cpu_percent,
            self.open_files,
            self.event_queue_len,
            self.mutation_queue_len,
            self.coalesced_events,
            self.journal_write_duration_ms,
            self.integrated_gpu_hint,
            self.memory_source.as_str(),
            self.membership_source.as_str(),
            self.psi_source.as_str(),
            self.rates.memory_growth_bytes_per_second,
            self.rates.available_memory_change_per_second,
            self.rates.swap_growth_bytes_per_second,
            self.rates.major_faults_per_second,
        )
    }

    pub fn parse(line: &str) -> Result<Self> {
        let values = line
            .split_whitespace()
            .map(|field| field.split_once('=').context("telemetry field lacks '='"))
            .collect::<Result<HashMap<_, _>>>()?;
        if required(&values, "v")?.parse::<u8>()? != TELEMETRY_VERSION {
            bail!("unsupported telemetry version");
        }
        Ok(Self {
            target_pid: parse(&values, "pid")?,
            target_start_time_ticks: parse(&values, "start")?,
            target_uid: parse(&values, "uid")?,
            timestamp_unix_ms: parse(&values, "ts")?,
            elapsed_ms: parse(&values, "elapsed")?,
            state: parse_state(required(&values, "state")?)?,
            memory_total_bytes: parse(&values, "mem_total")?,
            memory_available_bytes: parse(&values, "mem_available")?,
            swap_total_bytes: parse(&values, "swap_total")?,
            swap_used_bytes: parse(&values, "swap_used")?,
            global_psi_some_avg10: parse_option(&values, "psi_some")?,
            global_psi_full_avg10: parse_option(&values, "psi_full")?,
            cgroup_current_bytes: parse_option(&values, "cg_current")?,
            cgroup_peak_bytes: parse_option(&values, "cg_peak")?,
            cgroup_psi_some_avg10: parse_option(&values, "cg_psi_some")?,
            cgroup_psi_full_avg10: parse_option(&values, "cg_psi_full")?,
            cgroup_pgmajfault: parse_option(&values, "cg_pgmajfault")?,
            auxiliary_tree_rss_bytes: parse(&values, "tree_rss")?,
            membership_count: parse(&values, "members")?,
            event_deltas: MemoryEventDeltas {
                oom: parse(&values, "oom")?,
                oom_kill: parse(&values, "oom_kill")?,
                oom_group_kill: parse(&values, "oom_group_kill")?,
                ..MemoryEventDeltas::default()
            },
            backlog_max: parse(&values, "backlog")?,
            scan_duration_ms: parse(&values, "scan_ms")?,
            collection_failures: parse(&values, "failures")?,
            fenrir_rss_bytes: parse(&values, "self_rss")?,
            fenrir_cpu_percent: parse(&values, "self_cpu")?,
            open_files: parse(&values, "open_files")?,
            event_queue_len: parse(&values, "event_q")?,
            mutation_queue_len: parse(&values, "mutation_q")?,
            coalesced_events: parse(&values, "coalesced")?,
            journal_write_duration_ms: parse(&values, "journal_ms")?,
            integrated_gpu_hint: parse(&values, "igpu")?,
            memory_source: MetricSource::parse(required(&values, "memory_source")?)?,
            membership_source: MetricSource::parse(required(&values, "membership_source")?)?,
            psi_source: MetricSource::parse(required(&values, "psi_source")?)?,
            rates: MetricRates {
                memory_growth_bytes_per_second: parse(&values, "rate_memory")?,
                available_memory_change_per_second: parse(&values, "rate_available")?,
                swap_growth_bytes_per_second: parse(&values, "rate_swap")?,
                major_faults_per_second: parse(&values, "rate_pgmajfault")?,
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryBudgetEstimate {
    pub suggested_game_protection_bytes: u64,
    pub reserved_system_bytes: u64,
    pub reserved_desktop_bytes: u64,
    pub safety_margin_bytes: u64,
    pub integrated_gpu_reserve_bytes: u64,
    pub swap_pressure_reserve_bytes: u64,
    pub observed_outside_bytes: u64,
}

pub fn estimate_memory_budget(
    config: &PolicyBudgetConfig,
    total: u64,
    available: u64,
    swap_used: u64,
    game_current: u64,
    outside_current: u64,
    integrated_gpu: bool,
) -> MemoryBudgetEstimate {
    const MIB: u64 = 1_048_576;
    let system = config.system_reserve_mb.saturating_mul(MIB);
    let desktop = config.desktop_reserve_mb.saturating_mul(MIB);
    let safety = config.minimum_safety_margin_mb.saturating_mul(MIB);
    let gpu = if integrated_gpu { 512 * MIB } else { 0 };
    let configured_non_game = system.saturating_add(desktop);
    let non_game_headroom = configured_non_game.saturating_sub(outside_current);
    let swap_pressure = swap_used.min(safety);
    let reserves = non_game_headroom
        .saturating_add(safety)
        .saturating_add(gpu)
        .saturating_add(swap_pressure);
    let hard_cap = total.saturating_mul(u64::from(config.max_game_protection_percent)) / 100;
    let growth_room = available.saturating_sub(reserves);
    let suggested = game_current.saturating_add(growth_room).min(hard_cap);
    MemoryBudgetEstimate {
        suggested_game_protection_bytes: suggested,
        reserved_system_bytes: system,
        reserved_desktop_bytes: desktop,
        safety_margin_bytes: safety,
        integrated_gpu_reserve_bytes: gpu,
        swap_pressure_reserve_bytes: swap_pressure,
        observed_outside_bytes: outside_current,
    }
}

pub fn state_name(state: PressureState) -> &'static str {
    match state {
        PressureState::Normal => "normal",
        PressureState::Elevated => "elevated",
        PressureState::Critical => "critical",
        PressureState::Emergency => "emergency",
        PressureState::Recovering => "recovering",
    }
}

pub fn parse_state(value: &str) -> Result<PressureState> {
    match value {
        "normal" => Ok(PressureState::Normal),
        "elevated" => Ok(PressureState::Elevated),
        "critical" => Ok(PressureState::Critical),
        "emergency" => Ok(PressureState::Emergency),
        "recovering" => Ok(PressureState::Recovering),
        _ => bail!("unknown policy state {value}"),
    }
}

fn required<'a>(values: &'a HashMap<&str, &str>, key: &str) -> Result<&'a str> {
    values
        .get(key)
        .copied()
        .with_context(|| format!("missing telemetry field {key}"))
}

fn parse<T: std::str::FromStr>(values: &HashMap<&str, &str>, key: &str) -> Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    required(values, key)?
        .parse::<T>()
        .with_context(|| format!("invalid telemetry field {key}"))
}

fn parse_option<T: std::str::FromStr>(values: &HashMap<&str, &str>, key: &str) -> Result<Option<T>>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let value = required(values, key)?;
    if value == "-" {
        Ok(None)
    } else {
        Ok(Some(value.parse::<T>().with_context(|| {
            format!("invalid telemetry field {key}")
        })?))
    }
}

fn option_u64(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_owned(), |value| value.to_string())
}
fn option_f64(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_owned(), |value| format!("{value:.6}"))
}

#[cfg(test)]
mod tests {
    use super::{estimate_memory_budget, MetricRates, MetricSource, TelemetrySample};
    use crate::{
        config::PolicyBudgetConfig,
        domain::{policy::PressureState, runtime::MemoryEventDeltas},
    };

    #[test]
    fn telemetry_line_round_trip_is_deterministic() {
        let sample = TelemetrySample {
            target_pid: 42,
            target_start_time_ticks: 99,
            target_uid: 1000,
            timestamp_unix_ms: 1,
            elapsed_ms: 2,
            state: PressureState::Critical,
            memory_total_bytes: 8,
            memory_available_bytes: 3,
            swap_total_bytes: 4,
            swap_used_bytes: 1,
            global_psi_some_avg10: Some(1.25),
            global_psi_full_avg10: None,
            cgroup_current_bytes: Some(2),
            cgroup_peak_bytes: None,
            cgroup_psi_some_avg10: None,
            cgroup_psi_full_avg10: None,
            cgroup_pgmajfault: Some(9),
            auxiliary_tree_rss_bytes: 2,
            membership_count: 3,
            event_deltas: MemoryEventDeltas {
                oom: 1,
                ..MemoryEventDeltas::default()
            },
            backlog_max: 0,
            scan_duration_ms: 4,
            collection_failures: 0,
            fenrir_rss_bytes: 5,
            fenrir_cpu_percent: 0.5,
            open_files: 6,
            event_queue_len: 0,
            mutation_queue_len: 0,
            coalesced_events: 0,
            journal_write_duration_ms: 0,
            integrated_gpu_hint: false,
            memory_source: MetricSource::Cgroup,
            membership_source: MetricSource::Cgroup,
            psi_source: MetricSource::GlobalPsi,
            rates: MetricRates::default(),
        };
        assert_eq!(
            TelemetrySample::parse(&sample.to_line()).expect("parse"),
            sample
        );
    }

    #[test]
    fn budget_never_assigns_all_memory_to_game() {
        let config = PolicyBudgetConfig::default();
        let budget = estimate_memory_budget(
            &config,
            8_000_000_000,
            6_000_000_000,
            500_000_000,
            2_000_000_000,
            1_000_000_000,
            true,
        );
        assert!(budget.suggested_game_protection_bytes <= 5_600_000_000);
        assert!(budget.integrated_gpu_reserve_bytes > 0);
        assert!(budget.swap_pressure_reserve_bytes > 0);
    }
}

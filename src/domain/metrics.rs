#[derive(Debug, Clone, PartialEq)]
pub struct MemoryMetrics {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
}

impl MemoryMetrics {
    pub fn available_percent(&self) -> f64 {
        percent(self.available_bytes, self.total_bytes)
    }

    pub fn swap_used_percent(&self) -> f64 {
        if self.swap_total_bytes == 0 {
            0.0
        } else {
            percent(self.swap_used_bytes, self.swap_total_bytes)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PressureLine {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total_micros: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryPressure {
    pub some: PressureLine,
    pub full: Option<PressureLine>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemMetrics {
    pub memory: MemoryMetrics,
    pub pressure: Option<MemoryPressure>,
}

fn percent(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (part as f64 / total as f64) * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::MemoryMetrics;

    #[test]
    fn calculates_memory_and_swap_percentages() {
        let metrics = MemoryMetrics {
            total_bytes: 8_000,
            available_bytes: 2_000,
            swap_total_bytes: 4_000,
            swap_used_bytes: 3_000,
        };

        assert_eq!(metrics.available_percent(), 25.0);
        assert_eq!(metrics.swap_used_percent(), 75.0);
    }

    #[test]
    fn reports_zero_swap_usage_when_swap_is_disabled() {
        let metrics = MemoryMetrics {
            total_bytes: 8_000,
            available_bytes: 2_000,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
        };

        assert_eq!(metrics.swap_used_percent(), 0.0);
    }
}

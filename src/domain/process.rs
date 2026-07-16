#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_time_ticks: u64,
    pub uid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessMetrics {
    pub identity: ProcessIdentity,
    pub command: String,
    pub rss_bytes: u64,
    pub tree_rss_bytes: u64,
    pub descendant_pids: Vec<u32>,
}

impl ProcessMetrics {
    pub fn tree_process_count(&self) -> usize {
        self.descendant_pids.len() + 1
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessMemoryUsage {
    pub pid: u32,
    pub command: String,
    pub rss_bytes: u64,
}

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
};

use thiserror::Error;

use crate::domain::{
    metrics::MemoryMetrics,
    process::{ProcessIdentity, ProcessMemoryUsage, ProcessMetrics},
};
use crate::infrastructure::cgroup_discovery::parse_unified_cgroup;

const KIBIBYTE: u64 = 1024;

#[derive(Debug, Error)]
pub enum ProcfsError {
    #[error("failed to read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("missing required field {0} in meminfo")]
    MissingMeminfoField(&'static str),
    #[error("invalid value for {field} in meminfo: {value}")]
    InvalidMeminfoValue { field: String, value: String },
    #[error("MemTotal must be greater than zero")]
    ZeroMemoryTotal,
}

#[derive(Debug, Error)]
pub enum ProcessError {
    #[error("process {0} no longer exists")]
    Exited(u32),
    #[error("PID {pid} was reused; expected start time {expected}, found {actual}")]
    IdentityChanged {
        pid: u32,
        expected: u64,
        actual: u64,
    },
    #[error("process {pid} changed UID; expected {expected}, found {actual}")]
    UidChanged {
        pid: u32,
        expected: u32,
        actual: u32,
    },
    #[error("failed to access process {pid}: {source}")]
    Access { pid: u32, source: io::Error },
    #[error("invalid /proc/{pid}/stat: {reason}")]
    InvalidStat { pid: u32, reason: String },
    #[error("invalid /proc/{pid}/status: {reason}")]
    InvalidStatus { pid: u32, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessDetails {
    pub identity: ProcessIdentity,
    pub command: String,
    pub parent_pid: u32,
    pub uid: u32,
    pub kernel_thread: bool,
    pub cgroup: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserProcessSummary {
    pub pid: u32,
    pub parent_pid: u32,
    pub uid: u32,
    pub name: String,
    pub command: String,
    pub rss_bytes: u64,
    pub cgroup: PathBuf,
    pub eligible: bool,
    pub refusal_reason: Option<String>,
}

/// Returns a bounded view of processes owned by the daemon user. This is the
/// only process discovery API exposed to IPC; clients cannot select another UID.
pub fn list_current_user_processes(limit: usize) -> Result<Vec<UserProcessSummary>, ProcessError> {
    let uid = unsafe { libc::geteuid() };
    let snapshot = process_snapshot(Path::new("/proc"))?;
    let mut processes = snapshot
        .into_values()
        .filter_map(|stat| {
            let details = read_process_details(Path::new("/proc"), stat.pid).ok()?;
            if details.uid != uid {
                return None;
            }
            let rss_bytes = read_process_rss(Path::new("/proc"), stat.pid).unwrap_or(0);
            let eligible = stat.pid > 1 && !details.kernel_thread;
            Some(UserProcessSummary {
                pid: stat.pid,
                parent_pid: details.parent_pid,
                uid: details.uid,
                name: details.command.clone(),
                command: read_short_command(stat.pid).unwrap_or(details.command),
                rss_bytes,
                cgroup: details.cgroup,
                eligible,
                refusal_reason: (!eligible).then(|| {
                    if stat.pid <= 1 {
                        "PID 0/1 is never eligible".to_owned()
                    } else {
                        "kernel threads are never eligible".to_owned()
                    }
                }),
            })
        })
        .collect::<Vec<_>>();
    processes.sort_unstable_by_key(|process| std::cmp::Reverse(process.rss_bytes));
    processes.truncate(limit.min(512));
    Ok(processes)
}

fn read_short_command(pid: u32) -> Option<String> {
    let bytes = fs::read(Path::new("/proc").join(pid.to_string()).join("cmdline")).ok()?;
    let command = bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .take(4)
        .map(|part| String::from_utf8_lossy(part))
        .collect::<Vec<_>>()
        .join(" ");
    (!command.is_empty()).then(|| command.chars().take(160).collect())
}

#[derive(Debug, Clone)]
struct ProcStat {
    pid: u32,
    parent_pid: u32,
    start_time_ticks: u64,
    command: String,
    state: char,
}

#[derive(Debug, Clone)]
pub struct ProcessCollector {
    proc_root: PathBuf,
    identity: ProcessIdentity,
    command: String,
}

impl ProcessCollector {
    pub fn new(pid: u32) -> Result<Self, ProcessError> {
        Self::with_proc_root("/proc", pid)
    }

    pub fn with_proc_root(root: impl Into<PathBuf>, pid: u32) -> Result<Self, ProcessError> {
        let proc_root = root.into();
        let details = read_process_details(&proc_root, pid)?;
        Ok(Self {
            proc_root,
            identity: details.identity,
            command: details.command,
        })
    }

    pub fn with_identity(root: impl Into<PathBuf>, identity: ProcessIdentity) -> Self {
        Self {
            proc_root: root.into(),
            identity,
            command: String::new(),
        }
    }

    pub fn identity(&self) -> &ProcessIdentity {
        &self.identity
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn proc_root(&self) -> &Path {
        &self.proc_root
    }

    pub fn details(&self, pid: u32) -> Result<ProcessDetails, ProcessError> {
        read_process_details(&self.proc_root, pid)
    }

    pub fn tree_details(
        &self,
        process: &ProcessMetrics,
    ) -> Result<Vec<ProcessDetails>, ProcessError> {
        let mut details = Vec::with_capacity(process.tree_process_count());
        details.push(self.details(process.identity.pid)?);
        for pid in &process.descendant_pids {
            match self.details(*pid) {
                Ok(detail) => details.push(detail),
                Err(ProcessError::Exited(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(details)
    }

    pub fn collect(&self) -> Result<ProcessMetrics, ProcessError> {
        let current = read_process_details(&self.proc_root, self.identity.pid)?;
        if current.identity.start_time_ticks != self.identity.start_time_ticks {
            return Err(ProcessError::IdentityChanged {
                pid: self.identity.pid,
                expected: self.identity.start_time_ticks,
                actual: current.identity.start_time_ticks,
            });
        }
        if current.uid != self.identity.uid {
            return Err(ProcessError::UidChanged {
                pid: self.identity.pid,
                expected: self.identity.uid,
                actual: current.uid,
            });
        }

        let snapshot = process_snapshot(&self.proc_root)?;
        let descendants = descendants_of(self.identity.pid, &snapshot);
        let rss_bytes = read_process_rss(&self.proc_root, self.identity.pid)?;
        let tree_rss_bytes = descendants.iter().fold(rss_bytes, |total, pid| {
            total.saturating_add(read_process_rss(&self.proc_root, *pid).unwrap_or(0))
        });

        Ok(ProcessMetrics {
            identity: self.identity.clone(),
            command: current.command,
            rss_bytes,
            tree_rss_bytes,
            descendant_pids: descendants,
        })
    }

    pub fn largest_processes_outside_tree(
        &self,
        process: &ProcessMetrics,
        limit: usize,
    ) -> Result<Vec<ProcessMemoryUsage>, ProcessError> {
        let excluded: HashSet<u32> = process
            .descendant_pids
            .iter()
            .copied()
            .chain(std::iter::once(process.identity.pid))
            .collect();
        let mut processes = process_snapshot(&self.proc_root)?
            .into_values()
            .filter(|stat| !excluded.contains(&stat.pid))
            .filter_map(|stat| {
                read_process_rss(&self.proc_root, stat.pid)
                    .ok()
                    .map(|rss_bytes| ProcessMemoryUsage {
                        pid: stat.pid,
                        command: stat.command,
                        rss_bytes,
                    })
            })
            .collect::<Vec<_>>();
        processes.sort_unstable_by_key(|process| std::cmp::Reverse(process.rss_bytes));
        processes.truncate(limit);
        Ok(processes)
    }
}

pub fn read_meminfo(path: impl AsRef<Path>) -> Result<MemoryMetrics, ProcfsError> {
    let path = path.as_ref();
    let source = fs::read_to_string(path).map_err(|source| ProcfsError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    parse_meminfo(&source)
}

pub fn parse_meminfo(source: &str) -> Result<MemoryMetrics, ProcfsError> {
    let mut values = HashMap::new();
    for line in source.lines() {
        let Some((field, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(raw_value) = rest.split_whitespace().next() else {
            continue;
        };
        if matches!(
            field,
            "MemTotal" | "MemAvailable" | "SwapTotal" | "SwapFree"
        ) {
            let value = raw_value
                .parse::<u64>()
                .map_err(|_| ProcfsError::InvalidMeminfoValue {
                    field: field.to_owned(),
                    value: raw_value.to_owned(),
                })?;
            values.insert(field, value.saturating_mul(KIBIBYTE));
        }
    }

    let total_bytes = required_meminfo(&values, "MemTotal")?;
    if total_bytes == 0 {
        return Err(ProcfsError::ZeroMemoryTotal);
    }
    let available_bytes = required_meminfo(&values, "MemAvailable")?;
    let swap_total_bytes = required_meminfo(&values, "SwapTotal")?;
    let swap_free_bytes = required_meminfo(&values, "SwapFree")?;

    Ok(MemoryMetrics {
        total_bytes,
        available_bytes: available_bytes.min(total_bytes),
        swap_total_bytes,
        swap_used_bytes: swap_total_bytes.saturating_sub(swap_free_bytes),
    })
}

fn required_meminfo(values: &HashMap<&str, u64>, field: &'static str) -> Result<u64, ProcfsError> {
    values
        .get(field)
        .copied()
        .ok_or(ProcfsError::MissingMeminfoField(field))
}

fn read_process_stat(proc_root: &Path, pid: u32) -> Result<ProcStat, ProcessError> {
    let path = proc_root.join(pid.to_string()).join("stat");
    let source = fs::read_to_string(path).map_err(|source| map_process_io(pid, source))?;
    parse_process_stat(&source, pid)
}

fn read_process_details(proc_root: &Path, pid: u32) -> Result<ProcessDetails, ProcessError> {
    let stat = read_process_stat(proc_root, pid)?;
    if matches!(stat.state, 'Z' | 'X') {
        return Err(ProcessError::Exited(pid));
    }
    let status_path = proc_root.join(pid.to_string()).join("status");
    let status = fs::read_to_string(status_path).map_err(|source| map_process_io(pid, source))?;
    let uid = parse_status_uid(&status, pid)?;
    let kernel_thread = status
        .lines()
        .find_map(|line| line.strip_prefix("Kthread:"))
        .is_some_and(|value| value.trim() == "1");
    let cgroup_path = proc_root.join(pid.to_string()).join("cgroup");
    let cgroup_source =
        fs::read_to_string(cgroup_path).map_err(|source| map_process_io(pid, source))?;
    let cgroup =
        parse_unified_cgroup(&cgroup_source).map_err(|error| ProcessError::InvalidStatus {
            pid,
            reason: format!("invalid cgroup membership: {error}"),
        })?;

    Ok(ProcessDetails {
        identity: ProcessIdentity {
            pid,
            start_time_ticks: stat.start_time_ticks,
            uid,
        },
        command: stat.command,
        parent_pid: stat.parent_pid,
        uid,
        kernel_thread,
        cgroup,
    })
}

fn parse_process_stat(source: &str, expected_pid: u32) -> Result<ProcStat, ProcessError> {
    let open = source.find('(').ok_or_else(|| ProcessError::InvalidStat {
        pid: expected_pid,
        reason: "missing command opening parenthesis".to_owned(),
    })?;
    let close = source.rfind(')').ok_or_else(|| ProcessError::InvalidStat {
        pid: expected_pid,
        reason: "missing command closing parenthesis".to_owned(),
    })?;
    if close <= open {
        return Err(ProcessError::InvalidStat {
            pid: expected_pid,
            reason: "malformed command field".to_owned(),
        });
    }

    let pid = source[..open]
        .trim()
        .parse::<u32>()
        .map_err(|_| ProcessError::InvalidStat {
            pid: expected_pid,
            reason: "invalid PID field".to_owned(),
        })?;
    if pid != expected_pid {
        return Err(ProcessError::InvalidStat {
            pid: expected_pid,
            reason: format!("stat reports PID {pid}"),
        });
    }
    let fields: Vec<&str> = source[close + 1..].split_whitespace().collect();
    if fields.len() <= 19 {
        return Err(ProcessError::InvalidStat {
            pid,
            reason: "not enough fields".to_owned(),
        });
    }
    let parent_pid = parse_stat_field(fields[1], pid, "parent PID")?;
    let start_time_ticks = parse_stat_field(fields[19], pid, "start time")?;

    Ok(ProcStat {
        pid,
        parent_pid,
        start_time_ticks,
        command: source[open + 1..close].to_owned(),
        state: fields[0].chars().next().unwrap_or('?'),
    })
}

fn parse_stat_field<T>(raw: &str, pid: u32, name: &str) -> Result<T, ProcessError>
where
    T: std::str::FromStr,
{
    raw.parse::<T>().map_err(|_| ProcessError::InvalidStat {
        pid,
        reason: format!("invalid {name} field"),
    })
}

fn process_snapshot(proc_root: &Path) -> Result<HashMap<u32, ProcStat>, ProcessError> {
    let entries =
        fs::read_dir(proc_root).map_err(|source| ProcessError::Access { pid: 0, source })?;
    let mut snapshot = HashMap::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if let Ok(stat) = read_process_stat(proc_root, pid) {
            snapshot.insert(pid, stat);
        }
    }
    Ok(snapshot)
}

fn descendants_of(root_pid: u32, snapshot: &HashMap<u32, ProcStat>) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in snapshot.values() {
        children
            .entry(process.parent_pid)
            .or_default()
            .push(process.pid);
    }

    let mut descendants = Vec::new();
    let mut queue = VecDeque::from([root_pid]);
    let mut visited = HashSet::from([root_pid]);
    while let Some(parent) = queue.pop_front() {
        if let Some(direct_children) = children.get(&parent) {
            for child in direct_children {
                if visited.insert(*child) {
                    descendants.push(*child);
                    queue.push_back(*child);
                }
            }
        }
    }
    descendants.sort_unstable();
    descendants
}

fn read_process_rss(proc_root: &Path, pid: u32) -> Result<u64, ProcessError> {
    let path = proc_root.join(pid.to_string()).join("status");
    let source = fs::read_to_string(path).map_err(|source| map_process_io(pid, source))?;
    parse_status_rss(&source, pid)
}

fn parse_status_rss(source: &str, pid: u32) -> Result<u64, ProcessError> {
    let line = source
        .lines()
        .find(|line| line.starts_with("VmRSS:"))
        .ok_or_else(|| ProcessError::InvalidStatus {
            pid,
            reason: "missing VmRSS".to_owned(),
        })?;
    let raw = line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| ProcessError::InvalidStatus {
            pid,
            reason: "VmRSS has no value".to_owned(),
        })?;
    let kib = raw
        .parse::<u64>()
        .map_err(|_| ProcessError::InvalidStatus {
            pid,
            reason: format!("invalid VmRSS value {raw}"),
        })?;
    Ok(kib.saturating_mul(KIBIBYTE))
}

fn parse_status_uid(source: &str, pid: u32) -> Result<u32, ProcessError> {
    let raw = source
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|values| values.split_whitespace().next())
        .ok_or_else(|| ProcessError::InvalidStatus {
            pid,
            reason: "missing real UID".to_owned(),
        })?;
    raw.parse::<u32>().map_err(|_| ProcessError::InvalidStatus {
        pid,
        reason: format!("invalid UID value {raw}"),
    })
}

fn map_process_io(pid: u32, source: io::Error) -> ProcessError {
    if source.kind() == io::ErrorKind::NotFound {
        ProcessError::Exited(pid)
    } else {
        ProcessError::Access { pid, source }
    }
}

#[cfg(test)]
mod tests {
    use super::{descendants_of, parse_process_stat, parse_status_rss, ProcStat};
    use std::collections::HashMap;

    #[test]
    fn parses_stat_with_spaces_and_parentheses_in_command() {
        let mut fields = vec!["S".to_owned(), "7".to_owned()];
        fields.extend((5..=21).map(|_| "0".to_owned()));
        fields.push("999".to_owned());
        let source = format!("42 (game (demo)) {}", fields.join(" "));
        let stat = parse_process_stat(&source, 42).expect("fixture should parse");

        assert_eq!(stat.command, "game (demo)");
        assert_eq!(stat.parent_pid, 7);
        assert_eq!(stat.start_time_ticks, 999);
    }

    #[test]
    fn parses_rss_from_status() {
        let source = "Name:\tgame\nVmSize:\t1000 kB\nVmRSS:\t512 kB\n";
        assert_eq!(parse_status_rss(source, 42).expect("valid RSS"), 512 * 1024);
    }

    #[test]
    fn discovers_all_descendants_without_cycles() {
        let entries = [(1, 0), (2, 1), (3, 2), (4, 1), (5, 5)];
        let snapshot = entries
            .into_iter()
            .map(|(pid, parent_pid)| {
                (
                    pid,
                    ProcStat {
                        pid,
                        parent_pid,
                        start_time_ticks: 1,
                        command: pid.to_string(),
                        state: 'S',
                    },
                )
            })
            .collect::<HashMap<_, _>>();

        assert_eq!(descendants_of(1, &snapshot), vec![2, 3, 4]);
    }
}

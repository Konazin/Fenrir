use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use thiserror::Error;

use crate::{
    domain::cgroup::{CgroupEvents, CgroupMemoryEvents, CgroupMemoryMetrics, CgroupMemoryStat},
    infrastructure::psi::{parse_memory_pressure, PsiError},
};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CgroupParseError {
    #[error("invalid numeric value in {field}: {value}")]
    InvalidNumber { field: String, value: String },
    #[error("missing value for {0}")]
    MissingValue(String),
}

pub fn collect_cgroup_memory_metrics(path: &Path) -> Result<CgroupMemoryMetrics> {
    let current_bytes = read_number(&path.join("memory.current"))?;
    let peak_bytes = read_optional_number(&path.join("memory.peak"))?;
    let low_bytes = read_optional_limit(&path.join("memory.low"))?;
    let high_bytes = read_optional_limit(&path.join("memory.high"))?;
    let max_bytes = read_optional_limit(&path.join("memory.max"))?;
    let events = read_events(&path.join("memory.events"))?.unwrap_or_default();
    let events_local = read_events(&path.join("memory.events.local"))?;
    let stat = match fs::read_to_string(path.join("memory.stat")) {
        Ok(source) => parse_memory_stat(&source)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => CgroupMemoryStat::default(),
        Err(error) => return Err(error).context("failed to read memory.stat"),
    };
    let pressure = match fs::read_to_string(path.join("memory.pressure")) {
        Ok(source) => Some(parse_memory_pressure(&source)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("failed to read memory.pressure"),
    };

    Ok(CgroupMemoryMetrics {
        current_bytes,
        peak_bytes,
        low_bytes,
        high_bytes,
        max_bytes,
        oom_events: events.oom,
        oom_kill_events: events.oom_kill,
        high_events: events.high,
        max_events: events.max,
        events_local,
        stat,
        pressure,
    })
}

pub fn read_cgroup_members_recursive(root: &Path) -> Result<Vec<u32>> {
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("failed to canonicalize {}", root.display()))?;
    let mut queue = VecDeque::from([canonical_root.clone()]);
    let mut visited = HashSet::<PathBuf>::new();
    let mut members = HashSet::new();
    while let Some(directory) = queue.pop_front() {
        if !visited.insert(directory.clone()) {
            continue;
        }
        if !directory.starts_with(&canonical_root) {
            anyhow::bail!("cgroup subtree escaped its canonical root");
        }
        let procs_path = directory.join("cgroup.procs");
        match fs::read_to_string(&procs_path) {
            Ok(source) => {
                for raw in source.lines().filter(|line| !line.trim().is_empty()) {
                    let pid = raw.trim().parse::<u32>().with_context(|| {
                        format!("invalid PID in {}: {raw}", procs_path.display())
                    })?;
                    members.insert(pid);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to read {}", procs_path.display()))
            }
        }
        for entry in fs::read_dir(&directory)
            .with_context(|| format!("failed to enumerate {}", directory.display()))?
        {
            let entry = entry?;
            let metadata = entry.path().symlink_metadata()?;
            if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
                queue.push_back(entry.path().canonicalize()?);
            }
        }
    }
    let mut members = members.into_iter().collect::<Vec<_>>();
    members.sort_unstable();
    Ok(members)
}

pub fn read_cgroup_members(root: &Path) -> Result<Vec<u32>> {
    let path = root.join("cgroup.procs");
    let source =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut members = source
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|raw| {
            raw.trim()
                .parse::<u32>()
                .with_context(|| format!("invalid PID in {}: {raw}", path.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    members.sort_unstable();
    members.dedup();
    Ok(members)
}

pub fn read_cgroup_events(path: &Path) -> Result<CgroupEvents> {
    let source = fs::read_to_string(path.join("cgroup.events"))
        .with_context(|| format!("failed to read {}/cgroup.events", path.display()))?;
    let values = parse_key_values(&source)?;
    Ok(CgroupEvents {
        populated: values.get("populated").copied().unwrap_or_default() != 0,
        frozen: values.get("frozen").copied().unwrap_or_default() != 0,
    })
}

pub fn parse_limit(source: &str, field: &str) -> Result<Option<u64>, CgroupParseError> {
    let value = source.trim();
    if value == "max" {
        Ok(None)
    } else if value.is_empty() {
        Err(CgroupParseError::MissingValue(field.to_owned()))
    } else {
        value
            .parse::<u64>()
            .map(Some)
            .map_err(|_| CgroupParseError::InvalidNumber {
                field: field.to_owned(),
                value: value.to_owned(),
            })
    }
}

pub fn parse_memory_events(source: &str) -> Result<CgroupMemoryEvents, CgroupParseError> {
    let values = parse_key_values(source)?;
    Ok(CgroupMemoryEvents {
        low: copied_or_zero(&values, "low"),
        high: copied_or_zero(&values, "high"),
        max: copied_or_zero(&values, "max"),
        oom: copied_or_zero(&values, "oom"),
        oom_kill: copied_or_zero(&values, "oom_kill"),
        oom_group_kill: copied_or_zero(&values, "oom_group_kill"),
    })
}

pub fn parse_memory_stat(source: &str) -> Result<CgroupMemoryStat, CgroupParseError> {
    let values = parse_key_values(source)?;
    Ok(CgroupMemoryStat {
        anon: values.get("anon").copied(),
        file: values.get("file").copied(),
        kernel: values.get("kernel").copied(),
        kernel_stack: values.get("kernel_stack").copied(),
        pagetables: values.get("pagetables").copied(),
        sock: values.get("sock").copied(),
        shmem: values.get("shmem").copied(),
        file_mapped: values.get("file_mapped").copied(),
        file_dirty: values.get("file_dirty").copied(),
        inactive_anon: values.get("inactive_anon").copied(),
        active_anon: values.get("active_anon").copied(),
        inactive_file: values.get("inactive_file").copied(),
        active_file: values.get("active_file").copied(),
        workingset_refault: values.get("workingset_refault").copied(),
        pgfault: values.get("pgfault").copied(),
        pgmajfault: values.get("pgmajfault").copied(),
    })
}

fn parse_key_values(source: &str) -> Result<HashMap<&str, u64>, CgroupParseError> {
    let mut values = HashMap::new();
    for line in source.lines().filter(|line| !line.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let key = fields
            .next()
            .ok_or_else(|| CgroupParseError::MissingValue(line.to_owned()))?;
        let raw = fields
            .next()
            .ok_or_else(|| CgroupParseError::MissingValue(key.to_owned()))?;
        let value = raw
            .parse::<u64>()
            .map_err(|_| CgroupParseError::InvalidNumber {
                field: key.to_owned(),
                value: raw.to_owned(),
            })?;
        values.insert(key, value);
    }
    Ok(values)
}

fn copied_or_zero(values: &HashMap<&str, u64>, key: &str) -> u64 {
    values.get(key).copied().unwrap_or(0)
}

fn read_number(path: &Path) -> Result<u64> {
    let source =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    parse_limit(&source, &path.display().to_string())?
        .with_context(|| format!("{} unexpectedly contains max", path.display()))
}

fn read_optional_number(path: &Path) -> Result<Option<u64>> {
    match fs::read_to_string(path) {
        Ok(source) => parse_limit(&source, &path.display().to_string()).map_err(Into::into),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn read_optional_limit(path: &Path) -> Result<Option<u64>> {
    read_optional_number(path)
}

fn read_events(path: &Path) -> Result<Option<CgroupMemoryEvents>> {
    match fs::read_to_string(path) {
        Ok(source) => Ok(Some(parse_memory_events(&source)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

impl From<PsiError> for CgroupParseError {
    fn from(error: PsiError) -> Self {
        Self::MissingValue(error.to_string())
    }
}

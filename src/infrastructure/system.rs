use std::{fs, io, path::Path};

use anyhow::{Context, Result};

use crate::{
    domain::metrics::SystemMetrics,
    infrastructure::{procfs::read_meminfo, psi::read_memory_pressure_optional},
};

pub fn collect_system_metrics() -> Result<SystemMetrics> {
    collect_system_metrics_from("/proc/meminfo", "/proc/pressure/memory")
}

pub fn collect_system_metrics_from(
    meminfo_path: impl AsRef<Path>,
    pressure_path: impl AsRef<Path>,
) -> Result<SystemMetrics> {
    let memory = read_meminfo(meminfo_path).context("failed to collect memory metrics")?;
    let pressure = read_memory_pressure_optional(pressure_path)
        .context("failed to collect memory pressure metrics")?;
    Ok(SystemMetrics { memory, pressure })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Available,
    Unavailable,
    PermissionRequired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

pub fn doctor_checks() -> Vec<DoctorCheck> {
    vec![
        readable_file_check("procfs meminfo", "/proc/meminfo"),
        readable_file_check("memory PSI", "/proc/pressure/memory"),
        readable_file_check("cgroups v2", "/sys/fs/cgroup/cgroup.controllers"),
        path_check("systemd", "/run/systemd/system"),
        cgroup_write_check("/sys/fs/cgroup"),
    ]
}

fn readable_file_check(name: &'static str, path: &str) -> DoctorCheck {
    match fs::File::open(path) {
        Ok(_) => DoctorCheck {
            name,
            status: CheckStatus::Available,
            detail: path.to_owned(),
        },
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => DoctorCheck {
            name,
            status: CheckStatus::PermissionRequired,
            detail: format!("{path}: {error}"),
        },
        Err(error) => DoctorCheck {
            name,
            status: CheckStatus::Unavailable,
            detail: format!("{path}: {error}"),
        },
    }
}

fn path_check(name: &'static str, path: &str) -> DoctorCheck {
    if Path::new(path).exists() {
        DoctorCheck {
            name,
            status: CheckStatus::Available,
            detail: path.to_owned(),
        }
    } else {
        DoctorCheck {
            name,
            status: CheckStatus::Unavailable,
            detail: format!("{path} does not exist"),
        }
    }
}

fn cgroup_write_check(path: &str) -> DoctorCheck {
    let probe = Path::new(path).join("cgroup.procs");
    match fs::OpenOptions::new().write(true).open(&probe) {
        Ok(_) => DoctorCheck {
            name: "cgroup delegation",
            status: CheckStatus::Available,
            detail: format!("{} is writable", probe.display()),
        },
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => DoctorCheck {
            name: "cgroup delegation",
            status: CheckStatus::PermissionRequired,
            detail: format!("{} is not writable by this user", probe.display()),
        },
        Err(error) => DoctorCheck {
            name: "cgroup delegation",
            status: CheckStatus::Unavailable,
            detail: format!("{}: {error}", probe.display()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{collect_system_metrics_from, readable_file_check, CheckStatus};
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn degrades_cleanly_when_psi_is_absent() {
        let directory = tempdir().expect("temporary directory");
        let meminfo = directory.path().join("meminfo");
        fs::write(
            &meminfo,
            "MemTotal: 8000 kB\nMemAvailable: 2000 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n",
        )
        .expect("write fixture");

        let metrics = collect_system_metrics_from(&meminfo, directory.path().join("missing-psi"))
            .expect("missing PSI should be supported");

        assert!(metrics.pressure.is_none());
    }

    #[test]
    fn reports_absent_cgroups_v2_facility() {
        let directory = tempdir().expect("temporary directory");
        let missing = directory.path().join("cgroup.controllers");
        let missing = missing.to_string_lossy();

        let check = readable_file_check("cgroups v2", &missing);

        assert_eq!(check.status, CheckStatus::Unavailable);
    }
}

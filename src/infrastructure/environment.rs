use std::{
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;

use crate::{
    domain::{
        cgroup::{CgroupCapabilities, MemoryControllerState},
        environment::{CapabilityState, CgroupVersion, CompatibilityMode, EnvironmentProfile},
    },
    infrastructure::cgroup_discovery::{diagnose_memory_controller, discover_cgroup_capabilities},
};

pub fn detect_environment_profile() -> Result<EnvironmentProfile> {
    let capabilities = discover_cgroup_capabilities(None)?;
    Ok(profile_from_capabilities(&capabilities))
}

pub fn profile_from_capabilities(capabilities: &CgroupCapabilities) -> EnvironmentProfile {
    let memory_diagnosis = diagnose_memory_controller(capabilities, None);
    let memory_controller = match memory_diagnosis.state {
        MemoryControllerState::Ready(_) => CapabilityState::Available,
        MemoryControllerState::PermissionDenied(_) => CapabilityState::PermissionDenied,
        MemoryControllerState::RestrictedMountOrNamespace => CapabilityState::Restricted,
        MemoryControllerState::Unavailable => CapabilityState::Unavailable,
        _ => CapabilityState::Degraded,
    };
    let legacy_membership = fs::read_to_string("/proc/self/cgroup")
        .is_ok_and(|source| source.lines().any(|line| !line.starts_with("0::")));
    let cgroup_version = if capabilities.v2_available {
        CgroupVersion::V2
    } else if legacy_membership
        || capabilities
            .diagnostics
            .iter()
            .any(|reason| reason.contains("legacy-or-mixed"))
    {
        CgroupVersion::LegacyOrMixed
    } else {
        CgroupVersion::Unavailable
    };
    let psi_global = capability_for_file(Path::new("/proc/pressure/memory"));
    let psi_cgroup = if capabilities.memory_pressure_available {
        CapabilityState::Available
    } else {
        CapabilityState::Unavailable
    };
    let delegation = if capabilities.can_create_subgroup && capabilities.can_move_processes {
        CapabilityState::Available
    } else if capabilities.writable_base.is_some() {
        CapabilityState::Degraded
    } else {
        CapabilityState::PermissionDenied
    };
    let active_mode_supported = cgroup_version == CgroupVersion::V2
        && memory_controller == CapabilityState::Available
        && delegation == CapabilityState::Available;
    let compatibility = if active_mode_supported {
        CompatibilityMode::Full
    } else if cgroup_version == CgroupVersion::Unavailable {
        CompatibilityMode::Unsupported
    } else if cgroup_version != CgroupVersion::V2
        || memory_controller == CapabilityState::Unavailable
        || memory_controller == CapabilityState::Restricted
    {
        CompatibilityMode::ObserveOnly
    } else {
        CompatibilityMode::DryRunOnly
    };
    let mut reasons = Vec::new();
    reasons.push(match cgroup_version {
        CgroupVersion::V2 => "cgroup v2 detected".to_owned(),
        CgroupVersion::LegacyOrMixed => "legacy or mixed cgroup layout detected".to_owned(),
        CgroupVersion::Unavailable => "no usable cgroup hierarchy detected".to_owned(),
    });
    reasons.push(memory_diagnosis.reason);
    if delegation == CapabilityState::Available {
        reasons.push("delegated subtree permits subgroup creation and process movement".to_owned());
    } else {
        reasons.push("delegated subtree or process movement is unavailable".to_owned());
    }
    if psi_global != CapabilityState::Available {
        reasons.push("global memory PSI is unavailable".to_owned());
    }
    if psi_cgroup != CapabilityState::Available {
        reasons.push("per-cgroup memory PSI is unavailable".to_owned());
    }

    EnvironmentProfile {
        kernel_release: read_trimmed("/proc/sys/kernel/osrelease")
            .unwrap_or_else(|| "unavailable".to_owned()),
        distribution: distribution(),
        systemd_version: systemd_version(),
        cgroup_version,
        cgroup_namespace: cgroup_namespace_restricted()
            || capabilities
                .mount_root
                .as_deref()
                .is_some_and(|root| root != Path::new("/")),
        container_runtime: container_runtime(),
        lsm: active_lsms(),
        memory_controller,
        psi_global,
        psi_cgroup,
        delegation,
        active_mode_supported,
        compatibility,
        reasons,
    }
}

fn capability_for_file(path: &Path) -> CapabilityState {
    match fs::File::open(path) {
        Ok(_) => CapabilityState::Available,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            CapabilityState::PermissionDenied
        }
        Err(_) => CapabilityState::Unavailable,
    }
}

fn distribution() -> Option<String> {
    let source = fs::read_to_string("/etc/os-release").ok()?;
    for key in ["PRETTY_NAME=", "NAME=", "ID="] {
        if let Some(value) = source.lines().find_map(|line| line.strip_prefix(key)) {
            return Some(value.trim_matches('"').chars().take(128).collect());
        }
    }
    None
}

fn systemd_version() -> Option<String> {
    if let Ok(source) = fs::read_to_string("/run/systemd/system/unit-serialization") {
        if let Some(version) = source
            .lines()
            .find_map(|line| line.strip_prefix("systemd-version="))
        {
            return Some(version.chars().take(64).collect());
        }
    }
    let mut child = Command::new("systemctl")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => {
                let mut output = String::new();
                child.stdout.take()?.read_to_string(&mut output).ok()?;
                return output
                    .lines()
                    .next()
                    .map(|line| line.chars().take(64).collect());
            }
            Some(_) => return None,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn cgroup_namespace_restricted() -> bool {
    match (
        fs::read_link("/proc/self/ns/cgroup"),
        fs::read_link("/proc/1/ns/cgroup"),
    ) {
        (Ok(current), Ok(init)) => current != init,
        _ => false,
    }
}

fn container_runtime() -> Option<String> {
    if Path::new("/.dockerenv").exists() {
        return Some("docker-compatible".to_owned());
    }
    if Path::new("/run/.containerenv").exists() {
        return Some("podman-compatible".to_owned());
    }
    let source = fs::read_to_string("/proc/1/cgroup").unwrap_or_default();
    for runtime in ["kubepods", "docker", "libpod", "lxc"] {
        if source.contains(runtime) {
            return Some(runtime.to_owned());
        }
    }
    None
}

fn active_lsms() -> Vec<String> {
    let mut lsms = read_trimmed("/sys/kernel/security/lsm")
        .map(|source| {
            source
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if let Some(current) = read_trimmed("/proc/self/attr/current") {
        let name = if current.to_ascii_lowercase().contains("apparmor") {
            Some("apparmor")
        } else if current.contains(':') {
            Some("selinux")
        } else {
            None
        };
        if let Some(name) = name.filter(|name| !lsms.iter().any(|known| known == name)) {
            lsms.push(name.to_owned());
        }
    }
    lsms.sort_unstable();
    lsms
}

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_owned())
}

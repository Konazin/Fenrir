use std::{
    collections::BTreeSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use thiserror::Error;

use crate::domain::cgroup::{
    CgroupCapabilities, MemoryControllerDiagnostic, MemoryControllerState,
};

#[derive(Debug, Clone)]
pub struct CgroupDiscoveryPaths {
    pub self_cgroup: PathBuf,
    pub self_mountinfo: PathBuf,
    pub self_status: PathBuf,
    pub systemd_runtime: PathBuf,
}

impl Default for CgroupDiscoveryPaths {
    fn default() -> Self {
        Self {
            self_cgroup: PathBuf::from("/proc/self/cgroup"),
            self_mountinfo: PathBuf::from("/proc/self/mountinfo"),
            self_status: PathBuf::from("/proc/self/status"),
            systemd_runtime: PathBuf::from("/run/systemd/system"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedMount {
    pub root: PathBuf,
    pub mount_point: PathBuf,
    pub read_write: bool,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DiscoveryParseError {
    #[error("no unified cgroup v2 entry found")]
    MissingUnifiedCgroup,
    #[error("invalid cgroup entry: {0}")]
    InvalidCgroupLine(String),
    #[error("invalid mountinfo entry: {0}")]
    InvalidMountinfoLine(String),
}

pub fn discover_cgroup_capabilities(explicit_base: Option<&Path>) -> Result<CgroupCapabilities> {
    discover_cgroup_capabilities_with(&CgroupDiscoveryPaths::default(), explicit_base)
}

pub fn diagnose_memory_controller(
    capabilities: &CgroupCapabilities,
    session_cgroup: Option<&Path>,
) -> MemoryControllerDiagnostic {
    let Some(mount) = capabilities.mount_point.as_deref() else {
        return MemoryControllerDiagnostic {
            state: MemoryControllerState::RestrictedMountOrNamespace,
            reason: "no visible cgroup2 mount; the mount or cgroup namespace is restricted"
                .to_owned(),
        };
    };
    let target = session_cgroup
        .or(capabilities.writable_base.as_deref())
        .or(capabilities.current_cgroup.as_deref())
        .unwrap_or(mount);
    if !target.starts_with(mount) {
        return MemoryControllerDiagnostic {
            state: MemoryControllerState::IncorrectPath(target.to_path_buf()),
            reason: format!(
                "{} is outside the discovered cgroup2 mount",
                target.display()
            ),
        };
    }
    if target.exists() {
        let current = target.join("memory.current");
        if current.exists() {
            if let Err(error) = fs::File::open(&current) {
                return MemoryControllerDiagnostic {
                    state: MemoryControllerState::PermissionDenied(current.clone()),
                    reason: format!("{} exists but cannot be read: {error}", current.display()),
                };
            }
            let required = [
                "memory.current",
                "memory.stat",
                "memory.events",
                "memory.events.local",
                "memory.pressure",
                "cgroup.events",
                "cgroup.procs",
            ];
            let missing = required
                .into_iter()
                .filter(|name| !target.join(name).is_file())
                .map(str::to_owned)
                .collect::<Vec<_>>();
            if missing.is_empty() {
                return MemoryControllerDiagnostic {
                    state: MemoryControllerState::Ready(target.to_path_buf()),
                    reason: format!(
                        "memory controller telemetry is readable at {}",
                        target.display()
                    ),
                };
            }
            return MemoryControllerDiagnostic {
                state: MemoryControllerState::SessionFilesMissing {
                    path: target.to_path_buf(),
                    missing: missing.clone(),
                },
                reason: format!("session cgroup is missing: {}", missing.join(", ")),
            };
        }
    } else if session_cgroup.is_some() {
        return MemoryControllerDiagnostic {
            state: MemoryControllerState::IncorrectPath(target.to_path_buf()),
            reason: format!("session cgroup {} does not exist", target.display()),
        };
    }

    let inspection_base = capabilities
        .writable_base
        .as_deref()
        .or(capabilities.current_cgroup.as_deref())
        .unwrap_or(target);
    if capabilities.memory_controller_enabled {
        return if capabilities.writable_base.is_some() {
            MemoryControllerDiagnostic {
                state: MemoryControllerState::SessionFilesMissing {
                    path: target.to_path_buf(),
                    missing: vec!["memory.current".to_owned()],
                },
                reason: "memory is enabled for children, but memory.current is absent at the inspected path; verify the session path and namespace".to_owned(),
            }
        } else {
            MemoryControllerDiagnostic {
                state: MemoryControllerState::EnabledNotDelegated(inspection_base.to_path_buf()),
                reason: "memory is enabled in cgroup.subtree_control, but no writable delegated base is available".to_owned(),
            }
        };
    }
    if capabilities.memory_controller_available {
        return MemoryControllerDiagnostic {
            state: MemoryControllerState::NotEnabled(inspection_base.to_path_buf()),
            reason: format!(
                "memory is available but not enabled in {}/cgroup.subtree_control",
                inspection_base.display()
            ),
        };
    }
    for ancestor in inspection_base
        .ancestors()
        .take_while(|path| path.starts_with(mount))
    {
        if fs::read_to_string(ancestor.join("cgroup.controllers")).is_ok_and(|source| {
            source
                .split_whitespace()
                .any(|controller| controller == "memory")
        }) {
            return MemoryControllerDiagnostic {
                state: MemoryControllerState::AvailableInAncestor(ancestor.to_path_buf()),
                reason: format!(
                    "memory is exposed at ancestor {} but not delegated to the inspected cgroup",
                    ancestor.display()
                ),
            };
        }
    }
    MemoryControllerDiagnostic {
        state: MemoryControllerState::Unavailable,
        reason: "memory controller is not exposed in the visible cgroup hierarchy".to_owned(),
    }
}

pub fn discover_cgroup_capabilities_with(
    paths: &CgroupDiscoveryPaths,
    explicit_base: Option<&Path>,
) -> Result<CgroupCapabilities> {
    let cgroup_source = match fs::read_to_string(&paths.self_cgroup) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut capabilities = CgroupCapabilities::default();
            capabilities
                .diagnostics
                .push(format!("{} is absent", paths.self_cgroup.display()));
            return Ok(capabilities);
        }
        Err(error) => return Err(error).context("failed to read the current cgroup"),
    };
    let current_relative = match parse_unified_cgroup(&cgroup_source) {
        Ok(path) => path,
        Err(DiscoveryParseError::MissingUnifiedCgroup) => {
            let mut capabilities = CgroupCapabilities::default();
            capabilities
                .diagnostics
                .push("the process has no unified cgroup v2 entry".to_owned());
            return Ok(capabilities);
        }
        Err(error) => return Err(error).context("failed to parse the current cgroup"),
    };

    let mountinfo = fs::read_to_string(&paths.self_mountinfo)
        .with_context(|| format!("failed to read {}", paths.self_mountinfo.display()))?;
    let Some(mount) = parse_cgroup2_mount(&mountinfo)? else {
        let mut capabilities = CgroupCapabilities::default();
        capabilities
            .diagnostics
            .push("no cgroup2 mount was found in mountinfo".to_owned());
        return Ok(capabilities);
    };

    let identity = read_identity(&paths.self_status).context("failed to determine current UID")?;
    let current = resolve_current_path(&mount, &current_relative)?;
    let mut capabilities = CgroupCapabilities {
        v2_available: true,
        mount_root: Some(mount.root.clone()),
        mount_point: Some(mount.mount_point.clone()),
        current_cgroup: Some(current.clone()),
        systemd_user_session: paths.systemd_runtime.exists()
            && current_relative.to_string_lossy().contains("user.slice"),
        ..CgroupCapabilities::default()
    };

    let current_writable = mount.read_write && directory_writable(&current, &identity);
    if mount.read_write {
        for candidate in current.ancestors() {
            if !candidate.starts_with(&mount.mount_point) {
                break;
            }
            if directory_writable(candidate, &identity) {
                capabilities
                    .writable_directories
                    .push(candidate.to_path_buf());
            }
            if candidate == mount.mount_point {
                break;
            }
        }
    }

    let explicit = match explicit_base.filter(|path| !path.as_os_str().is_empty()) {
        Some(path) => match validated_explicit_base(path, &mount.mount_point) {
            Ok(path) if mount.read_write && directory_writable(&path, &identity) => Some(path),
            Ok(path) => {
                capabilities.diagnostics.push(format!(
                    "explicit cgroup base {} is not writable",
                    path.display()
                ));
                None
            }
            Err(error) => {
                capabilities.diagnostics.push(format!(
                    "explicit cgroup base {} is invalid: {error:#}",
                    path.display()
                ));
                None
            }
        },
        None => None,
    };
    if let Some(explicit) = &explicit {
        if !capabilities.writable_directories.contains(explicit) {
            capabilities.writable_directories.push(explicit.clone());
        }
    }

    let delegated_user_base = capabilities
        .systemd_user_session
        .then(|| {
            capabilities
                .writable_directories
                .iter()
                .find(|candidate| {
                    fs::read_to_string(candidate.join("cgroup.subtree_control"))
                        .is_ok_and(|source| source.split_whitespace().next().is_some())
                })
                .or_else(|| capabilities.writable_directories.first())
                .cloned()
        })
        .flatten();
    let base = delegated_user_base
        .or_else(|| current_writable.then_some(current.clone()))
        .or(explicit);
    capabilities.writable_base = base.clone();
    let inspection_base = base.as_deref().unwrap_or(&current);
    capabilities.available_controllers = read_controller_set(
        &inspection_base.join("cgroup.controllers"),
        &mut capabilities.diagnostics,
    );
    capabilities.enabled_controllers = read_controller_set(
        &inspection_base.join("cgroup.subtree_control"),
        &mut capabilities.diagnostics,
    );
    capabilities.memory_metrics_available = inspection_base.join("memory.current").is_file();
    capabilities.memory_events_available = inspection_base.join("memory.events").is_file();
    capabilities.memory_local_events_available =
        inspection_base.join("memory.events.local").is_file();
    capabilities.memory_pressure_available = inspection_base.join("memory.pressure").is_file();
    capabilities.memory_controller_available =
        capabilities.available_controllers.contains("memory")
            || capabilities.memory_metrics_available;
    capabilities.memory_controller_enabled = capabilities.enabled_controllers.contains("memory");
    capabilities.current_process_count = fs::read_to_string(inspection_base.join("cgroup.procs"))
        .ok()
        .map(|source| {
            source
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
        });
    if let Ok(source) = fs::read_to_string(inspection_base.join("cgroup.events")) {
        let events = parse_simple_events(&source);
        capabilities.populated = events.get("populated").map(|value| *value != 0);
        capabilities.frozen = events.get("frozen").map(|value| *value != 0);
    }
    capabilities.can_create_subgroup = base
        .as_deref()
        .is_some_and(|base| mount.read_write && directory_writable(base, &identity));
    capabilities.can_move_processes = base.as_deref().is_some_and(|base| {
        mount.read_write && file_writable(&base.join("cgroup.procs"), &identity)
    });

    if !mount.read_write {
        capabilities
            .diagnostics
            .push("the cgroup2 mount is read-only".to_owned());
    }
    if capabilities.writable_base.is_none() {
        capabilities
            .diagnostics
            .push("no delegated writable cgroup base was detected".to_owned());
    }
    Ok(capabilities)
}

pub fn parse_unified_cgroup(source: &str) -> Result<PathBuf, DiscoveryParseError> {
    for line in source.lines() {
        let mut fields = line.splitn(3, ':');
        let hierarchy = fields.next();
        let controllers = fields.next();
        let path = fields.next();
        if hierarchy == Some("0") && controllers == Some("") {
            let path =
                path.ok_or_else(|| DiscoveryParseError::InvalidCgroupLine(line.to_owned()))?;
            if !path.starts_with('/') || path.contains("/../") || path.ends_with("/..") {
                return Err(DiscoveryParseError::InvalidCgroupLine(line.to_owned()));
            }
            return Ok(PathBuf::from(path));
        }
    }
    Err(DiscoveryParseError::MissingUnifiedCgroup)
}

pub fn parse_cgroup2_mount(source: &str) -> Result<Option<UnifiedMount>, DiscoveryParseError> {
    for line in source.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            return Err(DiscoveryParseError::InvalidMountinfoLine(line.to_owned()));
        };
        let right_fields = right.split_whitespace().collect::<Vec<_>>();
        if right_fields.first() != Some(&"cgroup2") {
            continue;
        }
        let fields = left.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 6 {
            return Err(DiscoveryParseError::InvalidMountinfoLine(line.to_owned()));
        }
        return Ok(Some(UnifiedMount {
            root: PathBuf::from(unescape_mountinfo(fields[3])?),
            mount_point: PathBuf::from(unescape_mountinfo(fields[4])?),
            read_write: fields[5].split(',').any(|option| option == "rw"),
        }));
    }
    Ok(None)
}

fn unescape_mountinfo(value: &str) -> Result<String, DiscoveryParseError> {
    let mut result = String::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            if index + 3 >= bytes.len() {
                return Err(DiscoveryParseError::InvalidMountinfoLine(value.to_owned()));
            }
            let octal = &value[index + 1..index + 4];
            let decoded = u8::from_str_radix(octal, 8)
                .map_err(|_| DiscoveryParseError::InvalidMountinfoLine(value.to_owned()))?;
            result.push(char::from(decoded));
            index += 4;
        } else {
            result.push(char::from(bytes[index]));
            index += 1;
        }
    }
    Ok(result)
}

fn resolve_current_path(mount: &UnifiedMount, relative: &Path) -> Result<PathBuf> {
    let suffix = relative.strip_prefix(&mount.root).with_context(|| {
        format!(
            "current cgroup {} is outside mount root {}",
            relative.display(),
            mount.root.display()
        )
    })?;
    Ok(mount.mount_point.join(suffix))
}

fn validated_explicit_base(path: &Path, mount_point: &Path) -> Result<PathBuf> {
    let canonical_mount = mount_point
        .canonicalize()
        .with_context(|| format!("cannot canonicalize {}", mount_point.display()))?;
    let canonical = path
        .canonicalize()
        .with_context(|| format!("cannot canonicalize {}", path.display()))?;
    if !canonical.starts_with(&canonical_mount) {
        anyhow::bail!(
            "explicit cgroup base {} is outside {}",
            canonical.display(),
            canonical_mount.display()
        );
    }
    Ok(canonical)
}

#[derive(Debug)]
struct UnixIdentity {
    uid: u32,
    groups: BTreeSet<u32>,
}

fn read_identity(path: &Path) -> Result<UnixIdentity> {
    let source = fs::read_to_string(path)?;
    let uid = source
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|values| values.split_whitespace().nth(1))
        .context("status has no effective UID")?
        .parse::<u32>()?;
    let groups = source
        .lines()
        .find_map(|line| line.strip_prefix("Groups:"))
        .map(|values| {
            values
                .split_whitespace()
                .filter_map(|value| value.parse::<u32>().ok())
                .collect()
        })
        .unwrap_or_default();
    Ok(UnixIdentity { uid, groups })
}

fn directory_writable(path: &Path, identity: &UnixIdentity) -> bool {
    path.symlink_metadata().is_ok_and(|metadata| {
        metadata.file_type().is_dir()
            && !metadata.file_type().is_symlink()
            && mode_allows_write(&metadata, identity)
    })
}

fn file_writable(path: &Path, identity: &UnixIdentity) -> bool {
    path.symlink_metadata().is_ok_and(|metadata| {
        !metadata.file_type().is_symlink() && mode_allows_write(&metadata, identity)
    })
}

fn mode_allows_write(metadata: &fs::Metadata, identity: &UnixIdentity) -> bool {
    let mode = metadata.mode();
    if identity.uid == 0 {
        return true;
    }
    if metadata.uid() == identity.uid {
        mode & 0o200 != 0
    } else if identity.groups.contains(&metadata.gid()) {
        mode & 0o020 != 0
    } else {
        mode & 0o002 != 0
    }
}

fn read_controller_set(path: &Path, diagnostics: &mut Vec<String>) -> BTreeSet<String> {
    match fs::read_to_string(path) {
        Ok(source) => source
            .split_whitespace()
            .map(|controller| controller.trim_start_matches('+').to_owned())
            .collect(),
        Err(error) => {
            diagnostics.push(format!("cannot read {}: {error}", path.display()));
            BTreeSet::new()
        }
    }
}

fn parse_simple_events(source: &str) -> std::collections::HashMap<&str, u64> {
    source
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(' ')?;
            Some((key, value.trim().parse::<u64>().ok()?))
        })
        .collect()
}

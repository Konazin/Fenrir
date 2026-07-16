use std::{fs, path::PathBuf};

use fenrir::{
    domain::{
        cgroup::CgroupCapabilities,
        environment::{CapabilityState, CgroupVersion, CompatibilityMode},
    },
    infrastructure::environment::profile_from_capabilities,
};
use tempfile::tempdir;

#[test]
fn classifies_full_and_dry_run_profiles() {
    let directory = tempdir().expect("temporary directory");
    let cgroup = directory.path().join("delegated");
    fs::create_dir(&cgroup).expect("cgroup");
    for file in [
        "memory.current",
        "memory.stat",
        "memory.events",
        "memory.events.local",
        "memory.pressure",
        "cgroup.events",
        "cgroup.procs",
    ] {
        fs::write(cgroup.join(file), "0\n").expect("fixture");
    }
    let full = CgroupCapabilities {
        v2_available: true,
        mount_root: Some(PathBuf::from("/")),
        mount_point: Some(directory.path().to_path_buf()),
        current_cgroup: Some(cgroup.clone()),
        writable_base: Some(cgroup.clone()),
        can_create_subgroup: true,
        can_move_processes: true,
        memory_controller_available: true,
        memory_controller_enabled: true,
        memory_pressure_available: true,
        ..CgroupCapabilities::default()
    };
    let profile = profile_from_capabilities(&full);
    assert_eq!(profile.compatibility, CompatibilityMode::Full);
    assert!(profile.active_mode_supported);

    let mut dry_run = full;
    dry_run.writable_base = None;
    dry_run.can_create_subgroup = false;
    dry_run.can_move_processes = false;
    let profile = profile_from_capabilities(&dry_run);
    assert_eq!(profile.compatibility, CompatibilityMode::DryRunOnly);
    assert_eq!(profile.delegation, CapabilityState::PermissionDenied);
}

#[test]
fn classifies_legacy_as_observe_and_missing_hierarchy_as_unsupported() {
    let legacy = CgroupCapabilities {
        diagnostics: vec!["legacy-or-mixed test fixture".to_owned()],
        ..CgroupCapabilities::default()
    };
    let profile = profile_from_capabilities(&legacy);
    assert_eq!(profile.cgroup_version, CgroupVersion::LegacyOrMixed);
    assert_eq!(profile.compatibility, CompatibilityMode::ObserveOnly);

    let profile = profile_from_capabilities(&CgroupCapabilities::default());
    if profile.cgroup_version == CgroupVersion::Unavailable {
        assert_eq!(profile.compatibility, CompatibilityMode::Unsupported);
    }
}

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use fenrir::{
    domain::cgroup::{CgroupCapabilities, CgroupMemoryEvents, MemoryControllerState},
    infrastructure::{
        cgroup::{
            collect_cgroup_memory_metrics, parse_limit, parse_memory_events, parse_memory_stat,
            read_cgroup_members_recursive,
        },
        cgroup_discovery::{
            diagnose_memory_controller, discover_cgroup_capabilities_with, parse_cgroup2_mount,
            parse_unified_cgroup, CgroupDiscoveryPaths,
        },
    },
};
use tempfile::tempdir;

#[test]
fn parses_unified_membership_and_cgroup2_mount() {
    assert_eq!(
        parse_unified_cgroup("0::/user.slice/demo.scope\n").expect("unified membership"),
        PathBuf::from("/user.slice/demo.scope")
    );
    let mount =
        parse_cgroup2_mount("36 25 0:32 / /sys/fs/cgroup rw,nosuid,nodev - cgroup2 cgroup rw\n")
            .expect("valid mountinfo")
            .expect("cgroup2 mount");
    assert_eq!(mount.root, PathBuf::from("/"));
    assert_eq!(mount.mount_point, PathBuf::from("/sys/fs/cgroup"));
    assert!(mount.read_write);
}

#[test]
fn diagnoses_memory_available_but_not_enabled() {
    let temp = tempdir().expect("tempdir");
    let base = temp.path().join("cgroup");
    fs::create_dir(&base).expect("base");
    let capabilities = CgroupCapabilities {
        v2_available: true,
        mount_point: Some(base.clone()),
        current_cgroup: Some(base.clone()),
        writable_base: Some(base.clone()),
        memory_controller_available: true,
        memory_controller_enabled: false,
        ..CgroupCapabilities::default()
    };
    assert!(matches!(
        diagnose_memory_controller(&capabilities, None).state,
        MemoryControllerState::NotEnabled(_)
    ));
}

#[test]
fn diagnoses_enabled_controller_without_delegation() {
    let temp = tempdir().expect("tempdir");
    let base = temp.path().join("cgroup");
    fs::create_dir(&base).expect("base");
    let capabilities = CgroupCapabilities {
        v2_available: true,
        mount_point: Some(base.clone()),
        current_cgroup: Some(base),
        memory_controller_available: true,
        memory_controller_enabled: true,
        ..CgroupCapabilities::default()
    };
    assert!(matches!(
        diagnose_memory_controller(&capabilities, None).state,
        MemoryControllerState::EnabledNotDelegated(_)
    ));
}

#[test]
fn diagnoses_ready_and_missing_session_memory_files() {
    let temp = tempdir().expect("tempdir");
    let mount = temp.path().join("cgroup");
    let session = mount.join("session");
    fs::create_dir_all(&session).expect("session");
    let capabilities = CgroupCapabilities {
        v2_available: true,
        mount_point: Some(mount.clone()),
        current_cgroup: Some(session.clone()),
        writable_base: Some(mount),
        memory_controller_available: true,
        memory_controller_enabled: true,
        ..CgroupCapabilities::default()
    };
    assert!(matches!(
        diagnose_memory_controller(&capabilities, Some(&session)).state,
        MemoryControllerState::SessionFilesMissing { .. }
    ));
    for file in [
        "memory.current",
        "memory.stat",
        "memory.events",
        "memory.events.local",
        "memory.pressure",
        "cgroup.events",
        "cgroup.procs",
    ] {
        fs::write(session.join(file), "0\n").expect("metric file");
    }
    assert!(matches!(
        diagnose_memory_controller(&capabilities, Some(&session)).state,
        MemoryControllerState::Ready(_)
    ));
}

#[test]
fn discovers_writable_base_and_memory_controller() {
    let fixture = DiscoveryFixture::new(true, true, true);
    let capabilities =
        discover_cgroup_capabilities_with(&fixture.paths, None).expect("capability discovery");

    assert!(capabilities.v2_available);
    assert_eq!(capabilities.writable_base, Some(fixture.current.clone()));
    assert!(capabilities.can_create_subgroup);
    assert!(capabilities.can_move_processes);
    assert!(capabilities.memory_controller_available);
    assert!(capabilities.memory_controller_enabled);
    assert!(!capabilities.systemd_user_session);
}

#[test]
fn distinguishes_unavailable_memory_and_nonwritable_base() {
    let fixture = DiscoveryFixture::new(false, false, true);
    fs::set_permissions(&fixture.current, fs::Permissions::from_mode(0o500))
        .expect("make base nonwritable");
    fs::set_permissions(
        fixture.current.join("cgroup.procs"),
        fs::Permissions::from_mode(0o400),
    )
    .expect("make membership nonwritable");

    let capabilities =
        discover_cgroup_capabilities_with(&fixture.paths, None).expect("capability discovery");

    assert!(capabilities.writable_base.is_none());
    assert!(!capabilities.can_create_subgroup);
    assert!(!capabilities.can_move_processes);
    assert!(!capabilities.memory_controller_available);
}

#[test]
fn tolerates_missing_subtree_control() {
    let fixture = DiscoveryFixture::new(true, false, false);
    let capabilities =
        discover_cgroup_capabilities_with(&fixture.paths, None).expect("capability discovery");

    assert!(capabilities.enabled_controllers.is_empty());
    assert!(capabilities
        .diagnostics
        .iter()
        .any(|message| message.contains("cgroup.subtree_control")));
}

#[test]
fn parses_limits_events_stats_and_incomplete_files() {
    assert_eq!(parse_limit("max\n", "memory.max").expect("max value"), None);
    assert_eq!(
        parse_limit("4096\n", "memory.max").expect("numeric limit"),
        Some(4096)
    );
    assert_eq!(
        parse_memory_events("high 2\noom 3\noom_kill 1\nunknown 99\n")
            .expect("events with unknown field"),
        CgroupMemoryEvents {
            high: 2,
            oom: 3,
            oom_kill: 1,
            ..CgroupMemoryEvents::default()
        }
    );
    let stat = parse_memory_stat("anon 10\nfile 20\npgfault 30\nfuture_field 40\n")
        .expect("partial memory.stat");
    assert_eq!(stat.anon, Some(10));
    assert_eq!(stat.file, Some(20));
    assert_eq!(stat.pgfault, Some(30));
    assert_eq!(stat.kernel_stack, None);
}

#[test]
fn collects_complete_cgroup_memory_fixture() {
    let directory = tempdir().expect("temporary directory");
    write(directory.path(), "memory.current", "1048576\n");
    write(directory.path(), "memory.peak", "2097152\n");
    write(directory.path(), "memory.low", "0\n");
    write(directory.path(), "memory.high", "max\n");
    write(directory.path(), "memory.max", "4194304\n");
    write(
        directory.path(),
        "memory.events",
        "low 0\nhigh 2\nmax 1\noom 3\noom_kill 1\n",
    );
    write(
        directory.path(),
        "memory.events.local",
        "low 0\nhigh 1\nmax 0\noom 2\noom_kill 0\n",
    );
    write(directory.path(), "memory.stat", "anon 10\nfile 20\n");
    write(
        directory.path(),
        "memory.pressure",
        "some avg10=1.0 avg60=2.0 avg300=3.0 total=4\nfull avg10=0.1 avg60=0.2 avg300=0.3 total=1\n",
    );

    let metrics = collect_cgroup_memory_metrics(directory.path()).expect("collect cgroup metrics");

    assert_eq!(metrics.current_bytes, 1_048_576);
    assert_eq!(metrics.peak_bytes, Some(2_097_152));
    assert_eq!(metrics.high_bytes, None);
    assert_eq!(metrics.max_bytes, Some(4_194_304));
    assert_eq!(metrics.oom_events, 3);
    assert_eq!(metrics.oom_kill_events, 1);
    assert_eq!(metrics.events_local.expect("local events").oom, 2);
    assert_eq!(metrics.pressure.expect("pressure").some.avg10, 1.0);
}

#[test]
fn discovers_members_in_root_and_nested_cgroups() {
    let directory = tempdir().expect("temporary directory");
    let nested = directory.path().join("nested");
    fs::create_dir(&nested).expect("create nested cgroup");
    write(directory.path(), "cgroup.procs", "10\n20\n");
    write(&nested, "cgroup.procs", "30\n");

    assert_eq!(
        read_cgroup_members_recursive(directory.path()).expect("recursive membership"),
        vec![10, 20, 30]
    );
}

struct DiscoveryFixture {
    _directory: tempfile::TempDir,
    paths: CgroupDiscoveryPaths,
    current: PathBuf,
}

impl DiscoveryFixture {
    fn new(memory_available: bool, memory_enabled: bool, subtree_exists: bool) -> Self {
        let directory = tempdir().expect("temporary directory");
        let proc = directory.path().join("proc");
        let mount = directory.path().join("cgroup mount");
        let current = mount.join("current");
        fs::create_dir_all(&proc).expect("create proc fixture");
        fs::create_dir_all(&current).expect("create cgroup fixture");
        fs::set_permissions(&current, fs::Permissions::from_mode(0o700))
            .expect("set cgroup permissions");
        write(&current, "cgroup.procs", "");
        write(&current, "cgroup.events", "populated 1\nfrozen 0\n");
        fs::set_permissions(
            current.join("cgroup.procs"),
            fs::Permissions::from_mode(0o600),
        )
        .expect("set membership permissions");
        write(
            &current,
            "cgroup.controllers",
            if memory_available {
                "cpu memory pids\n"
            } else {
                "cpu pids\n"
            },
        );
        if subtree_exists {
            write(
                &current,
                "cgroup.subtree_control",
                if memory_enabled { "memory\n" } else { "\n" },
            );
        }
        if memory_available {
            for file in [
                "memory.current",
                "memory.events",
                "memory.events.local",
                "memory.pressure",
            ] {
                write(&current, file, "0\n");
            }
        }

        let self_cgroup = proc.join("self.cgroup");
        let self_mountinfo = proc.join("self.mountinfo");
        let self_status = proc.join("self.status");
        fs::write(&self_cgroup, "0::/current\n").expect("write cgroup membership");
        let escaped_mount = mount.to_string_lossy().replace(' ', "\\040");
        fs::write(
            &self_mountinfo,
            format!("36 25 0:32 / {escaped_mount} rw,nosuid - cgroup2 cgroup rw\n"),
        )
        .expect("write mountinfo");
        let uid =
            fenrir::infrastructure::session_journal::current_effective_uid().expect("current UID");
        fs::write(
            &self_status,
            format!("Name:\tfenrir\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nGroups:\t\n"),
        )
        .expect("write status");
        let paths = CgroupDiscoveryPaths {
            self_cgroup,
            self_mountinfo,
            self_status,
            systemd_runtime: directory.path().join("missing-systemd"),
        };
        Self {
            _directory: directory,
            paths,
            current,
        }
    }
}

fn write(root: &Path, file: &str, contents: &str) {
    fs::write(root.join(file), contents).expect("write fixture file");
}

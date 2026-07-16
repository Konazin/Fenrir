use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    cli::EnvironmentCommand,
    domain::environment::EnvironmentProfile,
    infrastructure::{
        cgroup_discovery::discover_cgroup_capabilities, environment::detect_environment_profile,
    },
};

pub const ENVIRONMENT_REPORT_FORMAT: &str = "FENRIR_ENVIRONMENT_REPORT_V1";

pub fn command(command: EnvironmentCommand) -> Result<()> {
    let profile = detect_environment_profile()?;
    match command {
        EnvironmentCommand::Inspect => {
            print_profile(&profile);
            Ok(())
        }
        EnvironmentCommand::Export { output } => export(&profile, &output),
        EnvironmentCommand::Capture { output } => capture(&profile, &output),
    }
}

pub fn print_profile(profile: &EnvironmentProfile) {
    println!("ENVIRONMENT PROFILE");
    println!("Compatibility: {:?}", profile.compatibility);
    println!("kernel:        {}", profile.kernel_release);
    println!("distribution:  {:?}", profile.distribution);
    println!("systemd:       {:?}", profile.systemd_version);
    println!("cgroup:        {:?}", profile.cgroup_version);
    println!("cgroup ns:     {}", profile.cgroup_namespace);
    println!("container:     {:?}", profile.container_runtime);
    println!("LSMs:          {:?}", profile.lsm);
    println!("memory:        {:?}", profile.memory_controller);
    println!(
        "PSI global/cg: {:?} / {:?}",
        profile.psi_global, profile.psi_cgroup
    );
    println!("delegation:    {:?}", profile.delegation);
    println!("active:        {}", profile.active_mode_supported);
    println!("Reason:");
    for reason in &profile.reasons {
        println!("- {reason}");
    }
}

fn export(profile: &EnvironmentProfile, output: &Path) -> Result<()> {
    let sanitized_profile = sanitized_profile(profile);
    let failures = sanitized_profile
        .reasons
        .iter()
        .filter(|reason| reason.contains("unavailable") || reason.contains("restricted"))
        .cloned()
        .collect();
    let report = LegacyEnvironmentReport {
        profile: sanitized_profile,
        tests: vec![
            ReportTest {
                name: "read-memory-controller".to_owned(),
                result: if profile.memory_controller
                    == crate::domain::environment::CapabilityState::Available
                {
                    "passed".to_owned()
                } else {
                    "degraded".to_owned()
                },
            },
            ReportTest {
                name: "controlled-write".to_owned(),
                result: "not-run: environment reporting is read-only".to_owned(),
            },
        ],
        failures,
        permanent_changes: false,
    };
    write_private_json(output, &report)?;
    println!("sanitized environment report: {}", output.display());
    Ok(())
}

fn capture(profile: &EnvironmentProfile, output: &Path) -> Result<()> {
    let capabilities = discover_cgroup_capabilities(None)?;
    let base = capabilities
        .writable_base
        .as_deref()
        .or(capabilities.current_cgroup.as_deref());
    let read = |name: &str| {
        base.and_then(|path| fs::read_to_string(path.join(name)).ok())
            .map(|value| sanitize_control_value(name, &value))
            .unwrap_or_default()
    };
    let known_files = [
        "cgroup.controllers",
        "cgroup.subtree_control",
        "cgroup.events",
        "cgroup.procs",
        "memory.current",
        "memory.events",
        "memory.events.local",
        "memory.low",
        "memory.peak",
        "memory.pressure",
        "memory.stat",
    ];
    let available_files = known_files
        .into_iter()
        .filter(|name| base.is_some_and(|path| path.join(name).is_file()))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let directory_mode = base
        .and_then(|path| path.metadata().ok())
        .map_or(0, |metadata| metadata.mode() & 0o777);
    let files_mode = base
        .and_then(|path| path.join("cgroup.procs").metadata().ok())
        .map_or(0, |metadata| metadata.mode() & 0o777);
    let mount_readonly = fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|source| {
            source
                .lines()
                .find(|line| {
                    line.split(" - ")
                        .nth(1)
                        .is_some_and(|tail| tail.starts_with("cgroup2 "))
                })
                .map(|line| {
                    !line
                        .split_whitespace()
                        .nth(5)
                        .unwrap_or("")
                        .split(',')
                        .any(|v| v == "rw")
                })
        })
        .unwrap_or(true);
    let mount_options = if mount_readonly { "ro" } else { "rw" };
    let report = EnvironmentCaptureReport {
        format: ENVIRONMENT_REPORT_FORMAT.to_owned(),
        captured_unix_seconds: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        profile: sanitized_profile(profile),
        fixture: CapturedCgroupFixture {
            proc_self_cgroup: "0::/captured\n".to_owned(),
            proc_self_mountinfo: format!(
                "1 1 0:1 / /sys/fs/cgroup {mount_options},nosuid - cgroup2 cgroup {mount_options}\n"
            ),
            controllers: read("cgroup.controllers"),
            subtree_control: read("cgroup.subtree_control"),
            available_files,
            directory_mode: format!("0{directory_mode:o}"),
            files_mode: format!("0{files_mode:o}"),
            unix_writable: capabilities.writable_base.is_some(),
            mount_readonly,
        },
        doctors: vec![
            ReportTest {
                name: "compatibility".to_owned(),
                result: format!("{:?}", profile.compatibility),
            },
            ReportTest {
                name: "cgroup-memory".to_owned(),
                result: format!("{:?}", profile.memory_controller),
            },
            ReportTest {
                name: "cgroup-delegation".to_owned(),
                result: format!("{:?}", profile.delegation),
            },
            ReportTest {
                name: "runtime-active".to_owned(),
                result: if profile.active_mode_supported {
                    "supported".to_owned()
                } else {
                    "fail-closed".to_owned()
                },
            },
        ],
        sanitization: SanitizationSummary {
            removed: vec![
                "username",
                "hostname",
                "home",
                "personal-paths",
                "commands",
                "pids",
                "machine-ids",
                "process-names",
                "environment-variables",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            raw_proc_files_collected: false,
            permanent_changes: false,
        },
    };
    validate_capture_sanitization(&report)?;
    write_private_json(output, &report)?;
    println!(
        "captured sanitized environment report: {}",
        output.display()
    );
    Ok(())
}

fn sanitize_control_value(name: &str, value: &str) -> String {
    match name {
        "cgroup.controllers" | "cgroup.subtree_control" => value
            .split_whitespace()
            .filter(|word| word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn sanitized_profile(profile: &EnvironmentProfile) -> EnvironmentProfile {
    let mut profile = profile.clone();
    profile.reasons = profile
        .reasons
        .into_iter()
        .map(|reason| {
            reason
                .split_whitespace()
                .map(|word| {
                    if word.starts_with('/') {
                        "<cgroup-path>"
                    } else {
                        word
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    profile
}

fn validate_capture_sanitization(report: &EnvironmentCaptureReport) -> Result<()> {
    anyhow::ensure!(report.format == ENVIRONMENT_REPORT_FORMAT);
    anyhow::ensure!(report.fixture.proc_self_cgroup == "0::/captured\n");
    anyhow::ensure!(!report.sanitization.raw_proc_files_collected);
    anyhow::ensure!(!report.sanitization.permanent_changes);
    let encoded = serde_json::to_string(report)?;
    for marker in ["/home/", "/root/", "=HOME", "cmdline="] {
        anyhow::ensure!(
            !encoded.contains(marker),
            "capture contains forbidden marker {marker}"
        );
    }
    Ok(())
}

fn write_private_json(output: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)
        .with_context(|| format!("refusing to overwrite report {}", output.display()))?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

#[derive(Debug, Serialize)]
struct LegacyEnvironmentReport {
    profile: EnvironmentProfile,
    tests: Vec<ReportTest>,
    failures: Vec<String>,
    permanent_changes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvironmentCaptureReport {
    pub format: String,
    pub captured_unix_seconds: u64,
    pub profile: EnvironmentProfile,
    pub fixture: CapturedCgroupFixture,
    pub doctors: Vec<ReportTest>,
    pub sanitization: SanitizationSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CapturedCgroupFixture {
    pub proc_self_cgroup: String,
    pub proc_self_mountinfo: String,
    pub controllers: String,
    pub subtree_control: String,
    pub available_files: Vec<String>,
    pub directory_mode: String,
    pub files_mode: String,
    pub unix_writable: bool,
    pub mount_readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SanitizationSummary {
    pub removed: Vec<String>,
    pub raw_proc_files_collected: bool,
    pub permanent_changes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReportTest {
    pub name: String,
    pub result: String,
}

#[cfg(test)]
mod tests {
    use super::{capture, export, EnvironmentCaptureReport, ENVIRONMENT_REPORT_FORMAT};
    use crate::domain::environment::{
        CapabilityState, CgroupVersion, CompatibilityMode, EnvironmentProfile,
    };

    fn profile() -> EnvironmentProfile {
        EnvironmentProfile {
            kernel_release: "test".to_owned(),
            distribution: None,
            systemd_version: None,
            cgroup_version: CgroupVersion::V2,
            cgroup_namespace: false,
            container_runtime: None,
            lsm: Vec::new(),
            memory_controller: CapabilityState::Available,
            psi_global: CapabilityState::Available,
            psi_cgroup: CapabilityState::Available,
            delegation: CapabilityState::PermissionDenied,
            active_mode_supported: false,
            compatibility: CompatibilityMode::DryRunOnly,
            reasons: vec!["metrics readable at /private/user/session".to_owned()],
        }
    }

    #[test]
    fn exported_report_redacts_absolute_paths() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let output = directory.path().join("report.json");
        export(&profile(), &output).expect("export");
        let source = std::fs::read_to_string(output).expect("report");
        assert!(!source.contains("/private/user/session"));
        assert!(source.contains("<cgroup-path>"));
    }

    #[test]
    fn capture_is_versioned_private_and_sanitized() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let output = directory.path().join("capture.json");
        capture(&profile(), &output).expect("capture");
        let source = std::fs::read_to_string(&output).expect("capture source");
        let report: EnvironmentCaptureReport = serde_json::from_str(&source).expect("schema");
        assert_eq!(report.format, ENVIRONMENT_REPORT_FORMAT);
        assert_eq!(report.fixture.proc_self_cgroup, "0::/captured\n");
        assert!(!source.contains("/private/user/session"));
        assert_eq!(
            std::fs::metadata(output).expect("metadata").mode() & 0o777,
            0o600
        );
    }

    use std::os::unix::fs::MetadataExt;
}

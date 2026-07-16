use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::{
    app::environment::{EnvironmentCaptureReport, ENVIRONMENT_REPORT_FORMAT},
    config::Config,
    domain::{policy::PolicyEngine, process::ProcessIdentity, telemetry::TelemetrySample},
    infrastructure::cgroup_discovery::{parse_cgroup2_mount, parse_unified_cgroup},
};

pub const CORPUS_FORMAT: &str = "FENRIR_CORPUS_V1";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScenarioManifest {
    #[serde(default)]
    format: Option<String>,
    name: String,
    expected_compatibility: String,
    expected_capability: String,
    memory_controller: String,
    writable: bool,
    namespace_restricted: bool,
    mount_readonly: bool,
    psi_cgroup: bool,
    memory_peak: bool,
    lsm_write_denied: bool,
    unix_writable: bool,
    external_move: bool,
    removed_during_collection: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PermissionMetadata {
    directory_mode: String,
    files_mode: String,
    unix_writable: bool,
    kernel_write_rejected: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryExpectation {
    scenario: String,
    deterministic: bool,
    expected_samples: usize,
    expected_final_state: String,
    expected_transition_ms: Vec<u64>,
    expected_first_reaction_ms: i64,
    max_oscillations: u64,
    expected_recommendation_kinds: Vec<String>,
}

pub fn validate() -> Result<()> {
    let root = Path::new("tests/corpus");
    let cgroup_count = validate_cgroup_corpus(&root.join("cgroup"))?;
    let telemetry_count = validate_telemetry_corpus(&root.join("telemetry"))?;
    if cgroup_count < 6 {
        bail!("cgroup corpus must contain at least six scenarios");
    }
    println!("CORPUS VALID: cgroup_scenarios={cgroup_count} telemetry_scenarios={telemetry_count}");
    Ok(())
}

pub fn list() -> Result<()> {
    let root = Path::new("tests/corpus/cgroup");
    println!("CORPUS FIXTURES ({CORPUS_FORMAT})");
    for entry in sorted_directories(root)? {
        let manifest: ScenarioManifest =
            toml::from_str(&fs::read_to_string(entry.join("manifest.toml"))?)?;
        let source = if manifest.format.as_deref() == Some(CORPUS_FORMAT) {
            "real-sanitized"
        } else {
            "synthetic"
        };
        println!(
            "{} source={source} compatibility={}",
            manifest.name, manifest.expected_compatibility
        );
    }
    Ok(())
}

pub fn import(report_path: &Path) -> Result<()> {
    let source = fs::read_to_string(report_path)
        .with_context(|| format!("failed to read report {}", report_path.display()))?;
    let report: EnvironmentCaptureReport = serde_json::from_str(&source).with_context(|| {
        format!(
            "invalid environment report schema: {}",
            report_path.display()
        )
    })?;
    let identifier = import_to_root(&report, Path::new("tests/corpus/cgroup"))?;
    println!("imported {identifier} ({CORPUS_FORMAT})");
    Ok(())
}

fn import_to_root(report: &EnvironmentCaptureReport, root: &Path) -> Result<String> {
    validate_report(report)?;
    let identifier = report_identifier(report)?;
    anyhow::ensure!(root.is_dir(), "corpus cgroup directory is unavailable");
    let destination = root.join(&identifier);
    anyhow::ensure!(
        !destination.exists(),
        "duplicate corpus fixture: {identifier}"
    );
    let temporary = root.join(format!(".{identifier}.import-{}", std::process::id()));
    anyhow::ensure!(
        !temporary.exists(),
        "stale corpus import exists: {}",
        temporary.display()
    );
    fs::create_dir(&temporary)?;
    let result = write_imported_fixture(&temporary, &identifier, report);
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&temporary);
        return Err(error);
    }
    fs::rename(&temporary, &destination)?;
    fs::File::open(root)?.sync_all()?;
    Ok(identifier)
}

fn validate_report(report: &EnvironmentCaptureReport) -> Result<()> {
    anyhow::ensure!(
        report.format == ENVIRONMENT_REPORT_FORMAT,
        "unsupported environment report version: {}",
        report.format
    );
    anyhow::ensure!(!report.sanitization.raw_proc_files_collected);
    anyhow::ensure!(!report.sanitization.permanent_changes);
    parse_unified_cgroup(&report.fixture.proc_self_cgroup)?;
    parse_cgroup2_mount(&report.fixture.proc_self_mountinfo)?
        .context("captured report lacks a sanitized cgroup2 mount")?;
    for name in &report.fixture.available_files {
        anyhow::ensure!(
            matches!(
                name.as_str(),
                "cgroup.controllers"
                    | "cgroup.subtree_control"
                    | "cgroup.events"
                    | "cgroup.procs"
                    | "memory.current"
                    | "memory.events"
                    | "memory.events.local"
                    | "memory.low"
                    | "memory.peak"
                    | "memory.pressure"
                    | "memory.stat"
            ),
            "unsafe or unknown fixture filename {name}"
        );
        anyhow::ensure!(
            !name.contains('/') && !name.contains(".."),
            "path traversal rejected"
        );
    }
    anyhow::ensure!(report.fixture.directory_mode.starts_with('0'));
    anyhow::ensure!(report.fixture.files_mode.starts_with('0'));
    Ok(())
}

fn report_identifier(report: &EnvironmentCaptureReport) -> Result<String> {
    let mut stable = report.clone();
    stable.captured_unix_seconds = 0;
    let encoded = serde_json::to_vec(&stable)?;
    let mut checksum = 0xcbf29ce484222325_u64;
    for byte in encoded {
        checksum ^= u64::from(byte);
        checksum = checksum.wrapping_mul(0x100000001b3);
    }
    Ok(format!("real-{checksum:016x}"))
}

fn write_imported_fixture(
    directory: &Path,
    identifier: &str,
    report: &EnvironmentCaptureReport,
) -> Result<()> {
    let memory_available = report
        .fixture
        .controllers
        .split_whitespace()
        .any(|v| v == "memory");
    let memory_enabled = report
        .fixture
        .subtree_control
        .split_whitespace()
        .any(|v| v == "memory");
    let expected_capability = if report.profile.cgroup_namespace || report.fixture.mount_readonly {
        "Restricted"
    } else if !memory_available {
        "Unavailable"
    } else if !memory_enabled {
        "NotEnabled"
    } else {
        "Ready"
    };
    let compatibility = format!("{:?}", report.profile.compatibility);
    let manifest = format!(
        "format = \"{CORPUS_FORMAT}\"\nname = \"{identifier}\"\nexpected_compatibility = \"{compatibility}\"\nexpected_capability = \"{expected_capability}\"\nmemory_controller = \"{}\"\nwritable = {}\nnamespace_restricted = {}\nmount_readonly = {}\npsi_cgroup = {}\nmemory_peak = {}\nlsm_write_denied = false\nunix_writable = {}\nexternal_move = false\nremoved_during_collection = false\n",
        if memory_enabled { "Enabled" } else if memory_available { "Disabled" } else { "Unavailable" },
        report.fixture.unix_writable,
        report.profile.cgroup_namespace,
        report.fixture.mount_readonly,
        report.fixture.available_files.iter().any(|v| v == "memory.pressure"),
        report.fixture.available_files.iter().any(|v| v == "memory.peak"),
        report.fixture.unix_writable,
    );
    write_new(directory.join("manifest.toml"), manifest.as_bytes())?;
    write_new(
        directory.join("proc-self-cgroup"),
        report.fixture.proc_self_cgroup.as_bytes(),
    )?;
    write_new(
        directory.join("proc-self-mountinfo"),
        report.fixture.proc_self_mountinfo.as_bytes(),
    )?;
    let metadata = format!(
        "directory_mode = \"{}\"\nfiles_mode = \"{}\"\nunix_writable = {}\nkernel_write_rejected = {}\n",
        report.fixture.directory_mode,
        report.fixture.files_mode,
        report.fixture.unix_writable,
        report.fixture.mount_readonly,
    );
    write_new(directory.join("metadata.toml"), metadata.as_bytes())?;
    write_new(
        directory.join("doctor.expected"),
        format!("Compatibility: {compatibility}\nMemory: {expected_capability}\n").as_bytes(),
    )?;
    let required = [
        "cgroup.controllers",
        "cgroup.subtree_control",
        "cgroup.events",
        "memory.current",
        "memory.stat",
        "memory.events",
        "memory.events.local",
        "memory.pressure",
    ];
    for name in required {
        if report
            .fixture
            .available_files
            .iter()
            .any(|available| available == name)
        {
            let value = fixture_value(name, report);
            write_new(directory.join(name), value.as_bytes())?;
        } else {
            write_new(directory.join(format!("{name}.absent")), b"")?;
        }
    }
    if report
        .fixture
        .available_files
        .iter()
        .any(|v| v == "memory.peak")
    {
        write_new(directory.join("memory.peak"), b"0\n")?;
    }
    if report
        .fixture
        .available_files
        .iter()
        .any(|v| v == "memory.low")
    {
        write_new(directory.join("memory.low"), b"0\n")?;
    }
    Ok(())
}

fn fixture_value<'a>(name: &str, report: &'a EnvironmentCaptureReport) -> &'a str {
    match name {
        "cgroup.controllers" => &report.fixture.controllers,
        "cgroup.subtree_control" => &report.fixture.subtree_control,
        "cgroup.events" => "populated 0\nfrozen 0\n",
        "memory.current" => "0\n",
        "memory.stat" => "anon 0\nfile 0\npgfault 0\npgmajfault 0\n",
        "memory.events" | "memory.events.local" => {
            "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0\n"
        }
        "memory.pressure" => "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        _ => "",
    }
}

fn write_new(path: PathBuf, value: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(value)?;
    file.sync_all()?;
    Ok(())
}

fn validate_cgroup_corpus(root: &Path) -> Result<usize> {
    let mut count = 0;
    for entry in sorted_directories(root)? {
        let manifest_path = entry.join("manifest.toml");
        let manifest: ScenarioManifest = toml::from_str(&fs::read_to_string(&manifest_path)?)
            .with_context(|| format!("invalid {}", manifest_path.display()))?;
        if let Some(format) = &manifest.format {
            anyhow::ensure!(
                format == CORPUS_FORMAT,
                "unsupported corpus version {format}"
            );
        }
        anyhow::ensure!(
            entry.file_name().and_then(|name| name.to_str()) == Some(&manifest.name),
            "scenario directory and manifest name differ"
        );
        let proc_cgroup = fs::read_to_string(entry.join("proc-self-cgroup"))?;
        let mountinfo = fs::read_to_string(entry.join("proc-self-mountinfo"))?;
        if manifest.expected_compatibility == "Unsupported" {
            anyhow::ensure!(parse_unified_cgroup(&proc_cgroup).is_err());
        } else {
            parse_unified_cgroup(&proc_cgroup)?;
            parse_cgroup2_mount(&mountinfo)?
                .with_context(|| format!("{} has no cgroup2 mount", manifest.name))?;
        }
        for fixture in [
            "cgroup.controllers",
            "cgroup.subtree_control",
            "cgroup.events",
            "memory.current",
            "memory.stat",
            "memory.events",
            "memory.events.local",
            "memory.pressure",
            "metadata.toml",
            "doctor.expected",
        ] {
            anyhow::ensure!(
                entry.join(fixture).is_file() || entry.join(format!("{fixture}.absent")).is_file(),
                "{} is missing fixture {fixture}",
                manifest.name
            );
        }
        let controllers = fs::read_to_string(entry.join("cgroup.controllers")).unwrap_or_default();
        let subtree = fs::read_to_string(entry.join("cgroup.subtree_control")).unwrap_or_default();
        let derived_capability = if manifest.expected_compatibility == "Unsupported" {
            "Unavailable"
        } else if manifest.namespace_restricted || manifest.mount_readonly {
            "Restricted"
        } else if !controllers
            .split_whitespace()
            .any(|value| value == "memory")
        {
            "Unavailable"
        } else if !subtree.split_whitespace().any(|value| value == "memory") {
            "NotEnabled"
        } else {
            "Ready"
        };
        anyhow::ensure!(derived_capability == manifest.expected_capability);
        let derived_mode = if manifest.expected_compatibility == "Unsupported" {
            "Unsupported"
        } else if manifest.namespace_restricted {
            "ObserveOnly"
        } else if manifest.writable
            && manifest.unix_writable
            && !manifest.mount_readonly
            && !manifest.lsm_write_denied
            && derived_capability == "Ready"
        {
            "Full"
        } else {
            "DryRunOnly"
        };
        anyhow::ensure!(derived_mode == manifest.expected_compatibility);
        anyhow::ensure!(matches!(
            manifest.memory_controller.as_str(),
            "Enabled" | "Disabled" | "Unavailable"
        ));
        let metadata: PermissionMetadata =
            toml::from_str(&fs::read_to_string(entry.join("metadata.toml"))?)?;
        anyhow::ensure!(metadata.unix_writable == manifest.unix_writable);
        anyhow::ensure!(
            metadata.kernel_write_rejected
                == (manifest.lsm_write_denied || manifest.mount_readonly)
        );
        anyhow::ensure!(metadata.directory_mode.starts_with('0'));
        anyhow::ensure!(metadata.files_mode.starts_with('0'));
        anyhow::ensure!(
            manifest.psi_cgroup == entry.join("memory.pressure").is_file(),
            "{} PSI presence differs from manifest",
            manifest.name
        );
        anyhow::ensure!(
            manifest.memory_peak == entry.join("memory.peak").is_file(),
            "{} memory.peak presence differs from manifest",
            manifest.name
        );
        let expected = fs::read_to_string(entry.join("doctor.expected"))?;
        anyhow::ensure!(expected.contains(derived_mode));
        let _covered_edge_cases = (manifest.external_move, manifest.removed_during_collection);
        count += 1;
    }
    Ok(count)
}

fn validate_telemetry_corpus(root: &Path) -> Result<usize> {
    let mut count = 0;
    for path in sorted_files_with_extension(root, "fenrir")? {
        let source = fs::read_to_string(&path)?;
        let samples = source
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(TelemetrySample::parse)
            .collect::<Result<Vec<_>>>()?;
        anyhow::ensure!(!samples.is_empty(), "{} is empty", path.display());
        let replay = || {
            let mut engine = PolicyEngine::new(Config::default());
            samples
                .iter()
                .map(|sample| {
                    engine.evaluate_runtime(
                        std::time::Duration::from_millis(sample.elapsed_ms),
                        &super::telemetry::sample_snapshot(sample),
                        &ProcessIdentity {
                            pid: sample.target_pid,
                            start_time_ticks: sample.target_start_time_ticks,
                            uid: sample.target_uid,
                        },
                    )
                })
                .collect::<Vec<_>>()
        };
        let decisions = replay();
        anyhow::ensure!(decisions == replay(), "{} replay diverged", path.display());
        let expected = path.with_extension("expected.toml");
        anyhow::ensure!(expected.is_file(), "missing {}", expected.display());
        let expectation: TelemetryExpectation = toml::from_str(&fs::read_to_string(&expected)?)?;
        anyhow::ensure!(expectation.deterministic);
        anyhow::ensure!(expectation.expected_samples == samples.len());
        anyhow::ensure!(
            path.file_stem().and_then(|name| name.to_str()) == Some(expectation.scenario.as_str())
        );
        let mut previous = crate::domain::policy::PressureState::Normal;
        let mut transitions = Vec::new();
        let mut first_reaction = None;
        let mut last_transition = 0;
        let mut oscillations = 0;
        let mut recommendations = BTreeSet::new();
        for (sample, decision) in samples.iter().zip(&decisions) {
            if decision.state != previous {
                transitions.push(sample.elapsed_ms);
                if sample.elapsed_ms.saturating_sub(last_transition)
                    < Config::default().telemetry.sample_interval_ms * 2
                {
                    oscillations += 1;
                }
                previous = decision.state;
                last_transition = sample.elapsed_ms;
            }
            if decision.state != crate::domain::policy::PressureState::Normal
                && first_reaction.is_none()
            {
                first_reaction = Some(sample.elapsed_ms);
            }
            for recommendation in &decision.recommendations {
                recommendations.insert(format!("{recommendation:?}"));
            }
        }
        anyhow::ensure!(format!("{previous:?}") == expectation.expected_final_state);
        anyhow::ensure!(transitions == expectation.expected_transition_ms);
        anyhow::ensure!(
            first_reaction.map_or(-1, |value| value as i64)
                == expectation.expected_first_reaction_ms
        );
        anyhow::ensure!(oscillations <= expectation.max_oscillations);
        for kind in expectation.expected_recommendation_kinds {
            anyhow::ensure!(recommendations.iter().any(|value| value.starts_with(&kind)));
        }
        count += 1;
    }
    Ok(count)
}

fn sorted_directories(root: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut paths = fs::read_dir(root)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    paths.sort_unstable();
    Ok(paths)
}

fn sorted_files_with_extension(root: &Path, extension: &str) -> Result<Vec<std::path::PathBuf>> {
    let mut unique = BTreeSet::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().and_then(|value| value.to_str()) == Some(extension) {
            unique.insert(path);
        }
    }
    Ok(unique.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden_report() -> EnvironmentCaptureReport {
        serde_json::from_str(include_str!(
            "../../tests/golden/environment-report-v1.json"
        ))
        .expect("golden report")
    }

    #[test]
    fn environment_report_and_corpus_manifest_match_v1_goldens() {
        let report = golden_report();
        validate_report(&report).expect("valid report");
        let directory = tempfile::tempdir().expect("tempdir");
        let fixture = directory.path().join("fixture");
        fs::create_dir(&fixture).expect("fixture directory");
        write_imported_fixture(&fixture, "real-golden", &report).expect("write fixture");
        assert_eq!(
            fs::read_to_string(fixture.join("manifest.toml")).expect("manifest"),
            include_str!("../../tests/golden/corpus-manifest-v1.toml")
        );
    }

    #[test]
    fn import_rejects_future_version_path_traversal_and_duplicate() {
        let mut report = golden_report();
        report.format = "FENRIR_ENVIRONMENT_REPORT_V2".to_owned();
        assert!(validate_report(&report).is_err());
        report = golden_report();
        report.fixture.available_files.push("../escape".to_owned());
        assert!(validate_report(&report).is_err());

        report = golden_report();
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().join("cgroup");
        fs::create_dir(&root).expect("root");
        let first = import_to_root(&report, &root).expect("first import");
        assert!(root.join(&first).is_dir());
        assert!(import_to_root(&report, &root).is_err());
    }
}

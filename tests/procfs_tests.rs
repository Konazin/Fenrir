use std::fs;

use fenrir::infrastructure::procfs::{read_meminfo, ProcessCollector, ProcessError};
use tempfile::tempdir;

#[test]
fn reads_meminfo_fixture_and_calculates_usage() {
    let path = format!("{}/tests/fixtures/meminfo.txt", env!("CARGO_MANIFEST_DIR"));
    let memory = read_meminfo(path).expect("valid meminfo fixture");

    assert_eq!(memory.total_bytes, 8_000_000 * 1024);
    assert_eq!(memory.available_percent(), 20.0);
    assert_eq!(memory.swap_used_bytes, 1_500_000 * 1024);
    assert_eq!(memory.swap_used_percent(), 75.0);
}

#[test]
fn reports_target_exit_during_collection() {
    let directory = tempdir().expect("temporary directory");
    write_process(directory.path(), 123, 1, 10_000, 512);
    let collector =
        ProcessCollector::with_proc_root(directory.path(), 123).expect("target initially exists");
    fs::remove_dir_all(directory.path().join("123")).expect("remove target fixture");

    let error = collector.collect().expect_err("target should have exited");

    assert!(matches!(error, ProcessError::Exited(123)));
}

#[test]
fn refuses_reused_pid() {
    let directory = tempdir().expect("temporary directory");
    write_process(directory.path(), 123, 1, 10_000, 512);
    let collector =
        ProcessCollector::with_proc_root(directory.path(), 123).expect("target initially exists");
    write_process(directory.path(), 123, 1, 20_000, 512);

    let error = collector.collect().expect_err("PID reuse must be detected");

    assert!(matches!(
        error,
        ProcessError::IdentityChanged {
            pid: 123,
            expected: 10_000,
            actual: 20_000
        }
    ));
}

#[test]
fn refuses_uid_change_for_same_pid_and_start_time() {
    let directory = tempdir().expect("temporary directory");
    write_process(directory.path(), 123, 1, 10_000, 512);
    let collector =
        ProcessCollector::with_proc_root(directory.path(), 123).expect("target initially exists");
    fs::write(
        directory.path().join("123/status"),
        "Name:\tfixture\nUid:\t1001\t1001\t1001\t1001\nVmRSS:\t512 kB\n",
    )
    .expect("change uid fixture");

    assert!(matches!(
        collector.collect(),
        Err(ProcessError::UidChanged {
            pid: 123,
            expected: 1000,
            actual: 1001
        })
    ));
}

#[test]
fn treats_zombie_as_exited_even_while_proc_entry_exists() {
    let directory = tempdir().expect("temporary directory");
    write_process(directory.path(), 123, 1, 10_000, 0);
    let collector = ProcessCollector::with_proc_root(directory.path(), 123).expect("live target");
    let stat_path = directory.path().join("123/stat");
    let stat = fs::read_to_string(&stat_path).expect("stat fixture");
    fs::write(&stat_path, stat.replacen(") S ", ") Z ", 1)).expect("zombie fixture");

    assert!(matches!(
        collector.collect(),
        Err(ProcessError::Exited(123))
    ));
}

#[test]
fn aggregates_descendant_rss() {
    let directory = tempdir().expect("temporary directory");
    write_process(directory.path(), 100, 1, 1_000, 100);
    write_process(directory.path(), 101, 100, 1_001, 200);
    write_process(directory.path(), 102, 101, 1_002, 300);
    write_process(directory.path(), 200, 1, 2_000, 900);
    let collector =
        ProcessCollector::with_proc_root(directory.path(), 100).expect("target initially exists");

    let metrics = collector.collect().expect("collect process tree");

    assert_eq!(metrics.descendant_pids, vec![101, 102]);
    assert_eq!(metrics.rss_bytes, 100 * 1024);
    assert_eq!(metrics.tree_rss_bytes, 600 * 1024);
    assert_eq!(metrics.tree_process_count(), 3);
}

fn write_process(root: &std::path::Path, pid: u32, parent: u32, start: u64, rss_kib: u64) {
    let process = root.join(pid.to_string());
    fs::create_dir_all(&process).expect("create process fixture");

    let mut fields = vec!["S".to_owned(), parent.to_string()];
    fields.extend((5..=21).map(|_| "0".to_owned()));
    fields.push(start.to_string());
    fields.extend(["0".to_owned(), "0".to_owned()]);
    let stat = format!("{pid} (fixture {pid}) {}\n", fields.join(" "));
    fs::write(process.join("stat"), stat).expect("write stat fixture");
    fs::write(
        process.join("status"),
        format!("Name:\tfixture\nUid:\t1000\t1000\t1000\t1000\nVmRSS:\t{rss_kib} kB\n"),
    )
    .expect("write status fixture");
    fs::write(process.join("cgroup"), "0::/fixture\n").expect("write cgroup fixture");
}

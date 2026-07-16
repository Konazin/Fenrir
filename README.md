# Fenrir

Fenrir is a game-oriented memory orchestration daemon for Linux. It observes memory pressure, models gradual policy decisions, and runs a bounded, rollback-first cgroup v2 session lifecycle.

The default remains safe: memory protection is disabled and simulated by default, session commands are dry-run unless `--active` is supplied, and process movement additionally requires `cgroup.mode = "active"` plus `allow_process_move = true`. The only experimental memory control Fenrir can write is per-session `memory.low`, behind independent opt-ins. Fenrir never drops caches, freezes or kills processes, changes sysctls, or writes `memory.min`, `memory.high`, or `memory.max`.

## Current capabilities

- memory and swap metrics from `/proc/meminfo`;
- system and per-cgroup memory PSI;
- process identity by PID, `start_time_ticks`, and UID, including zombie/exit detection;
- pure multi-signal pressure policy with hysteresis and recovery;
- cgroup v2 mount/current-membership discovery from `/proc/self/mountinfo` and `/proc/self/cgroup`;
- controller, delegation, systemd user-session, metric, OOM-event, and permission capabilities;
- parsing of `memory.current`, `memory.peak`, limits, `memory.stat`, `memory.events`, `memory.events.local`, and `memory.pressure`;
- pure `GameSession` lifecycle and structured action/rollback plans;
- atomic, owner-validated, private session journals;
- opt-in subgroup creation, process attach, and idempotent best-effort rollback;
- journal listing, inspection, startup warnings, and crash recovery for one or all sessions;
- deterministic rollback handling for original, session-root, session-subgroup, external, exited, and reused-PID cases;
- a `RuntimeState` lifecycle and single-flight finalizer shared by game exit, cgroup empty, signals, cancellation, attach failure, and collector failure;
- exclusive per-session `flock` locks with owner/mode validation and symlink rejection;
- bounded event/mutation queues, coalesced signals, a priority shutdown watch, and one mutation worker;
- convergent attach with finite rounds, continuous bounded rescans, backpressure, and inherited-child journaling;
- cgroup-authoritative membership plus unified system/cgroup/backlog/collection-health snapshots;
- serialized deltas for cumulative memory events, including reset detection;
- granular `memory.current` diagnosis covering controller, delegation, path, namespace, files, and permission failures;
- bounded live telemetry, streaming analysis, deterministic offline policy replay, signed rates, and simulated memory budgets;
- Fenrir RSS/CPU/open-file, collector, queue, coalescence, journal-latency, and file-growth overhead metrics;
- sanitized environment profiles and `Full`/`DryRunOnly`/`ObserveOnly`/`Unsupported` compatibility classification;
- a checked-in corpus with seven synthetic cgroup topologies, a real sanitized host fixture, and fourteen deterministic telemetry scenarios;
- a bounded dedicated journal writer with monotonic checkpoints, checksums, retention, crash-safe compaction, critical acknowledgements, backpressure metrics, and last-valid recovery;
- experimental, reversible `memory.low` planning, simulation, verified application, journaled recovery, and external-change refusal;
- offline policy comparison across multiple configurations without automatic ranking;
- ignored real-kernel tests covering real memory-controller reads, late children, cgroup membership, SIGINT, SIGTERM, normal exit, rollback, journal finalization, and removal.
- a versioned Sober/Roblox profile detected primarily through the exact Flatpak application ID and cgroup membership, with process names used only as low-confidence diagnostics;
- conservative 2/4/8 GiB recommendations calculated by the daemon, including a backend block on Experimental at 2 GiB and CPU/scan diagnostics;
- a resident Tauri tray client with configurable close/startup behavior, safe no-tray fallback, bounded visual state, and 1/5/10 s visibility-aware polling (2 s under Critical/Emergency).

## Build and commands

Fenrir requires Linux and stable Rust 1.85 or newer.

```bash
cargo build --release

cargo run -- inspect
cargo run -- doctor
cargo run -- cgroup inspect
cargo run -- cgroup doctor
cargo run -- runtime inspect
cargo run -- runtime doctor
cargo run -- environment inspect
cargo run -- environment export --output environment.json
cargo run -- environment capture --output environment-report.json
cargo run -- corpus import environment-report.json
cargo run -- corpus list
cargo run -- corpus validate
cargo run -- memory inspect --pid 1234
cargo run -- memory plan --pid 1234
cargo run -- telemetry inspect --pid 1234
cargo run -- telemetry record --pid 1234 --duration 60 --output run.ftl
cargo run -- telemetry analyze run.ftl
cargo run -- policy simulate run.ftl
cargo run -- policy compare --telemetry tests/corpus/telemetry/gradual-pressure.fenrir \
  --config config/fenrir.example.toml \
  --config tests/corpus/config/candidate.toml

cargo run -- session plan --pid 1234
cargo run -- session create --pid 1234 --dry-run
cargo run -- session attach --pid 1234 --dry-run
cargo run -- session rollback --session fenrir-... --dry-run
cargo run -- session list
cargo run -- session inspect --session fenrir-...
cargo run -- session recover --session fenrir-... --dry-run
cargo run -- session recover --all --dry-run

cargo run -- monitor --pid 1234
cargo run -- run --pid 1234 --cgroup-mode observe --once
cargo run -- run --pid 1234 --cgroup-mode dry-run
cargo run -- --config config/fenrir.example.toml config validate
```

### Game-session daemon and desktop console

The daemon can be installed as a systemd user service without root. Installation writes a private unit for the current executable, reloads the user manager, and deliberately does not enable or start it:

```bash
fenrir service install
fenrir service start
fenrir service status
fenrir service restart
fenrir service stop
fenrir service uninstall
```

The Tauri console in `ui/` connects to the private Unix socket automatically. Its Safe preset is Observe-only, Balanced is simulated dry-run, and Experimental is Active behind every existing opt-in, an exact PID-bound confirmation, and a manual `memory.low` apply capped to a first step of at most 256 MiB. No preset applies `memory.low` automatically. Closing the window hides it in the tray when supported and never stops the daemon or session; a no-tray desktop falls back to exiting only the interface. Finalized sessions produce private sanitized `GameSessionReport` JSON files under the Fenrir runtime directory.

Build the Debian desktop artifact with Rust 1.88+:

```bash
cd ui
npm install
npm run tauri build
```

See [the game-ready validation guide](docs/game-ready.md), [the Sober profile contract](docs/profiles/sober-roblox.md), and [the limited-VM matrix](docs/vm-validation/README.md) for the complete flows and reproducible evidence.

Omitting `--config` uses built-in defaults equivalent to the example file. `RUST_LOG` and `-v`/`-vv` control log verbosity.

## Safety gates for active mode

Journaled dry-run is the default even if neither `--dry-run` nor `--active` is present. The three operation levels are:

- `plan`: read-only, with zero persistent writes;
- `dry-run`: no cgroup writes, but `create` and `attach` persist a private recovery journal;
- `active`: journal checkpoints plus explicitly authorized cgroup writes.

An active `run` requires all independent gates:

```toml
[cgroup]
enabled = true
mode = "active"

[cgroup.experimental]
allow_process_move = true
allow_subtree_control_write = false

[runtime]
active_enabled = true

[runtime.experimental]
allow_active_run = true
```

Then invoke `run --cgroup-mode active`. Contradictory combinations fail during configuration validation. Explicit session mutations continue to require their `--active` CLI flag.

Before moving a process, Fenrir revalidates its PID start time, UID, kernel-thread status, protected-process configuration, and current cgroup. PID 0, PID 1, foreign-UID processes, reused PIDs, kernel threads, and configured protected process names are refused.

## Cgroup discovery

Discovery does not probe by writing. It:

1. parses the unified membership from `/proc/self/cgroup`;
2. finds the actual `cgroup2` mount and mount root through `/proc/self/mountinfo`;
3. resolves the current absolute cgroup;
4. detects a systemd user session;
5. evaluates mount and Unix permission metadata;
6. prefers the nearest writable delegated ancestor with controllers already enabled, avoiding a process-bearing leaf that cannot delegate domain controllers;
7. reports controllers, subtree enablement, membership, memory metrics, OOM events, and pressure support;
8. falls back to an observation-only plan when no valid delegated base exists.

An explicit base is canonicalized and rejected if it escapes the cgroup2 mount. Fenrir does not insist on writing the cgroup root.

## Session architecture

```text
src/
├── actions/
│   └── cgroup_actions.rs       gated filesystem writes and rollback
├── app/
│   ├── monitor.rs              observation-only monitor loop
│   ├── runtime.rs              collectors, aggregator, worker, attach, shutdown
│   ├── runtime_control.rs      lifecycle, bounded signals, coalescence
│   ├── session.rs              structured session planning
│   ├── session_guard.rs        single-flight async finalization
│   ├── session_manager.rs      CLI orchestration and journal checkpoints
│   └── telemetry.rs            bounded recording, analysis and replay
├── domain/
│   ├── cgroup.rs               capabilities and cgroup metric models
│   ├── runtime.rs              events, commands, health and unified snapshots
│   ├── session.rs              pure GameSession lifecycle and plans
│   ├── policy.rs               pure pressure state machine
│   └── telemetry.rs            samples, rates, format and budget model
└── infrastructure/
    ├── cgroup.rs               cgroup metric parsing/collection
    ├── cgroup_discovery.rs     read-only environment discovery
    ├── procfs.rs               process identity/tree inspection
    ├── session_lock.rs         exclusive kernel-backed session locks
    └── session_journal.rs      secure atomic persistence
```

`GameSession` contains its generated safe ID, initial PID/start time, owner UID, destination, mode, lifecycle, timestamps, known PIDs, original memberships/values, applied actions, rollback errors, and rollback status. It has no direct dependency on `/proc` or the filesystem.

Lifecycle states are `Created`, `Prepared`, `Attached`, `Running`, `Stopping`, `RolledBack`, and `Failed`. Invalid transitions are rejected by the domain model.

The concurrent runtime is deliberately narrower:

```text
Collectors → shared snapshots → policy engine → bounded mutation queue → one mutation worker
                 ↑                                      ↑
        coalesced bounded events              priority shutdown watch
```

The mutation worker remains the only logical authority for cgroups, journals, and session state. Blocking cgroupfs work runs through `spawn_blocking`; one dedicated physical journal writer owns ordered persistence behind a bounded channel. The session lock is held for the worker's lifetime. Once `Finalizing` wins, pending attaches are cancelled and new mutations are rejected.

## Journal

The journal uses `$XDG_RUNTIME_DIR/fenrir/sessions` when the runtime directory is owned by the current UID. Its fallback is `/tmp/fenrir-<uid>/sessions`.

- directories are private and cannot be symlinks;
- journal files use mode `0600` and must belong to the current UID;
- session IDs are generated internally and path-safe;
- writes use a new temporary file, `sync_all`, atomic rename, and directory sync;
- every save first appends a `FENRIR_JOURNAL_V1` checkpoint containing a monotonic sequence, checksum, and hex-encoded snapshot;
- recovery accepts the last complete, checksum-valid, monotonically ordered checkpoint and leaves truncated or corrupt tails untouched for analysis;
- the initial plan is persisted before active operations;
- every destructive cgroup mutation requires an acknowledged critical checkpoint immediately before it and a new checkpoint after it;
- journals remain present after partial or failed rollback.
- per-session lock files use real nonblocking `flock`; file existence is never treated as ownership;
- recovery reloads the journal after acquiring the lock.

During `run`, a single `fenrir-journal-writer` OS thread owns the physical journal. Its bounded queue never silently drops critical checkpoints: critical producers wait up to `runtime.journal.checkpoint_timeout_ms` and stop mutation on failure; informative snapshots may coalesce. Shutdown flushes critical work before joining the writer. Queue depth, critical pending count, informational coalescence, last persisted sequence, write latency, and failures are exposed as journal health metrics. Telemetry has a separate writer and cannot occupy this queue.

Retention is enabled by default. At a size or checkpoint threshold, the same writer retains the newest complete snapshots that fit the configured bounds. Compaction reads valid monotonic records, writes and syncs a private temporary journal, atomically renames it, syncs the directory, and verifies the replacement. The old journal remains authoritative before rename; a replacement visible after rename is independently checksummed and recoverable. Corrupt or truncated journals are preserved and never compacted.

```toml
[journal.retention]
enabled = true
max_file_size_mb = 16
max_checkpoints = 2048
compact_after_checkpoints = 512
keep_recent_checkpoints = 64
```

`session list` inventories journals, `session inspect` exposes their recorded state, and `session recover` reuses the safe rollback path. Starting `run` or `monitor` warns about incomplete active journals without recovering them automatically.

## Dry-run behavior

`session plan` performs no writes. `session create --dry-run` and `session attach --dry-run` print the exact reads, proposed cgroup path, controller operations, each process movement, inverse rollback actions, risks, and observational fallback. They persist only the local session journal; they never write cgroup control files or change process membership.

`run --cgroup-mode dry-run` persists a session journal, runs bounded collectors and policy evaluation, simulates attach, and records rollback as unnecessary without writing cgroup files.

`run --cgroup-mode observe` performs no session or cgroup writes and uses the process tree as its membership source.

## Rollback

Rollback is reverse-order, best-effort, and idempotent. It:

- skips processes that exited;
- refuses reused PIDs, changed UIDs, protected processes, and unexpected memberships;
- confirms every destination after a move;
- continues after individual failures and accumulates errors;
- removes a session cgroup only after `cgroup.procs` is confirmed empty;
- restores a controller only when Fenrir recorded enabling it;
- records `Complete`, `Partial`, `Impossible`, or `Unnecessary` without deleting the journal.

Repeating rollback returns the recorded result without repeating mutations. A process already in its original cgroup is treated as restored; a process in the Fenrir root or a Fenrir sub-cgroup is moved back; an externally moved process is refused; exited processes require no move; PID reuse is refused; and unknown remaining members produce a partial rollback with their PIDs recorded.

## Pressure policy

The pressure engine remains independent from session execution. In active sessions it consumes global and cgroup PSI, signed rates for `MemAvailable`, cgroup memory and swap, `pgmajfault`, OOM deltas, pressure duration, backlog, and collection health. It correlates signals, keeps hysteresis and recovery windows, reacts immediately to real OOM evidence, and never enters `Emergency` merely because telemetry failed. Missing optional cgroup files degrade health while membership and rollback remain active.

General policy recommendations remain simulation-only: continue monitoring, increase sampling, protect a calculated amount of game memory, reserve system memory, or warn of imminent OOM. A separate experimental `MemoryProtectionRecommendation` can translate a corroborated `Critical` state into a bounded `memory.low` plan. Its budget honors system, desktop, safety, swap-pressure and iGPU reserves; memory outside the game cgroup; current game consumption; a hard percentage cap; hysteresis; and rate limiting. `Emergency` never increases game protection.

### Experimental `memory.low`

`memory plan` and runtime mode `simulate` use the exact planner used by active mode without writing. Active application additionally requires `Compatibility: Full`, an active runtime/session, a held session lock, healthy essential telemetry, a validated session cgroup, `enabled = true`, `mode = "active"`, and `allow_memory_low_write = true`. Any missing gate fails closed.

```toml
[memory_protection]
enabled = false
mode = "simulate"
apply_on_state = "Critical"
restore_on_recovery = true
restore_on_exit = true
minimum_low_mb = 256
maximum_low_mb = 4096
max_percent_of_total_ram = 50
system_reserve_mb = 1536
desktop_reserve_mb = 768
safety_margin_mb = 512
adjustment_step_mb = 256
minimum_adjustment_interval_seconds = 10
recovery_stability_seconds = 20

[memory_protection.experimental]
allow_memory_low_write = false
```

Every write follows `plan → critical checkpoint → revalidate → write → verify → critical checkpoint` on the mutation worker's blocking task. The pre-write record stores the original and pending target. Rollback restores only when the current value equals the Fenrir-applied or pending value; a different external value is recorded and never overwritten. A missing cgroup or divergent verification produces partial rollback and preserves the journal.

## Telemetry and offline replay

`telemetry inspect` takes one live snapshot, identifies every source (`cgroup`, `procfs`, `global-psi`, `fallback`, or `unavailable`), prints the granular memory-controller diagnosis, overhead, calculated rates, experimental budget, and simulated recommendations. `telemetry record` follows the target if active runtime moves it to another cgroup and stops when the duration expires, the target exits, or the hard file limit is reached.

Recording uses one dedicated OS writer thread, one bounded `sync_channel`, one `BufWriter`, periodic flushes, mode `0600`, `create_new`, and a hard byte limit. A full queue drops informative samples and increments a counter; it cannot delay the independent critical journal/rollback path. No unbounded history is retained in memory.

The documented `FENRIR_TELEMETRY_V1` format is one ASCII `key=value` sample per line. Fields are whitespace-separated and values contain no whitespace. The stable version field is `v=1`; remaining fields cover target PID/start time/UID, wall and elapsed time, policy state, global memory/swap/PSI, cgroup current/peak/PSI/`pgmajfault`, auxiliary tree RSS, membership, OOM deltas, backlog, scan/failure/queue/journal metrics, Fenrir RSS/CPU/open files, an integrated-GPU hint, metric sources, and signed rates. Unknown format versions or missing/invalid fields fail analysis explicitly.

`telemetry analyze` streams the file without loading it into memory and reports peaks, minima, OOMs, time per policy state, membership changes, backlog/failures, collector time, file size, and mean/peak Fenrir overhead. `policy simulate` also streams the recording through a fresh policy engine, using only recorded data; it reports transitions, first reaction, rapid oscillations, apparent false positives, time recovering, and all recommendations. Passing a different `--config` allows safe comparison of calibration settings.

The relevant limits are disabled for automatic recording by default; an explicit `telemetry record` command is itself the opt-in:

```toml
[telemetry]
enabled = false
sample_interval_ms = 1000
max_samples_in_memory = 300
max_file_size_mb = 64
flush_interval_seconds = 5

[policy.budget]
system_reserve_mb = 1536
desktop_reserve_mb = 768
minimum_safety_margin_mb = 512
max_game_protection_percent = 70
```

## Memory-controller diagnosis

`cgroup doctor`, `runtime doctor`, and `telemetry inspect` distinguish a controller that is unavailable, visible only in an ancestor, not present in `cgroup.subtree_control`, enabled without a writable delegation, missing session files, outside the discovered mount, hidden by a mount/cgroup namespace, or unreadable due to permissions. `Ready(path)` means the required memory, PSI, event, membership, and cgroup event files are readable at that path.

## Environment compatibility and corpus

`environment inspect` detects the kernel, distribution, cgroup version/namespace, common container markers, active LSMs, memory/PSI capabilities, delegation, and supported compatibility mode without relying on shell commands. `environment export` writes the compact legacy profile. `environment capture` writes `FENRIR_ENVIRONMENT_REPORT_V1`: a private, non-overwriting structural report containing normalized cgroup membership/mount topology, controller/file availability, permissions, LSMs, capabilities, and doctor outcomes. It replaces the real membership with `/captured` and never exports raw `/proc` files, environment variables, commands, PIDs, process names, hostnames, machine IDs, or personal paths.

Active mode now requires both configuration gates and `Compatibility: Full`. `DryRunOnly` means cgroup v2 metrics are usable but safe delegation or movement is missing; `ObserveOnly` covers legacy, restricted namespace, or insufficient controller visibility; `Unsupported` means no usable hierarchy was found. Both doctors print the exact reasons.

[`tests/corpus`](tests/corpus) contains seven synthetic cgroup scenarios plus an imported real sanitized host fixture. `corpus import` strictly validates the report schema/version, accepts only whitelisted fixture filenames, derives an identifier from canonical report content rather than capture time, rejects traversal/duplicates, and never overwrites a fixture. Imported manifests carry `FENRIR_CORPUS_V1`. The scenarios cover delegated systemd, no delegation, read-only container, disabled controller, nested namespace, legacy/mixed hierarchy, LSM rejection, absent files, external movement, and removal during collection.

Fourteen telemetry scenarios cover normal load, gradual and sudden pressure, swap growth, PSI, major faults, OOM/OOM kill, counter reset, degraded collection, backlog, membership, iGPU sharing, and recovery. Every expectation records sample count, final state, transition timestamps, first reaction, oscillation ceiling, and recommendation kinds. `corpus validate` runs the real parsers and replays every file twice.

`policy compare` streams the same recording through each supplied configuration and prints transitions, first reaction, state durations, recommendations, oscillations, degraded/lost events, and differences from the first configuration. It deliberately does not label a configuration as better.

## Limitations

- systemd user-session delegation is detected, but Fenrir does not call `systemd-run` or D-Bus.
- Controller permission checks are metadata-based; a kernel or LSM may still reject an opt-in write.
- `flock` protects cooperating Fenrir processes on the same host/runtime directory; it is not a distributed lock.
- PPID remains an auxiliary discovery source for descendants outside the cgroup; the cgroup is authoritative after attach.
- A first telemetry sample can use procfs fallback while an active runtime is moving the target; subsequent samples re-resolve the target cgroup.
- Critical journal callers still wait for durability acknowledgement by design; slow storage therefore delays the mutation itself, but that wait occurs on the blocking pool and does not block a Tokio runtime thread.
- Environment detection recognizes common container and LSM indicators but cannot prove every vendor-specific LSM denial without an opt-in confined test harness.
- The checked-in real corpus currently represents one sanitized host; more kernels, distributions, containers, namespaces, and enforced LSM profiles are still needed.
- Compaction retains complete recent snapshots, but does not retain every superseded historical checkpoint indefinitely; corrupt originals are deliberately left uncompacted for forensics.
- iGPU input is conservative and remains a hint; no vendor-specific GPU memory API is used.
- No `memory.min`, `memory.high`, `memory.max`, freeze, termination, GUI, launcher integration, or eBPF.
- The active lifecycle passed a delegated transient systemd-user-service test, but broader distribution, kernel, systemd, and LSM coverage is still needed.

## Development and safe local smoke test

Automated tests use temporary fake procfs/cgroup trees and never require root.

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
git diff --check

cargo run -- cgroup doctor
cargo run -- runtime inspect
cargo run -- runtime doctor
cargo run -- environment inspect
cargo run -- environment capture --output /tmp/fenrir-report.json
cargo run -- corpus validate
cargo run -- session plan --pid $$
cargo run -- run --pid $$ --cgroup-mode observe --once
cargo run -- run --pid $$ --cgroup-mode dry-run --once
```

Do not use `--active` with your interactive shell. For later active validation, use a disposable process inside a known delegated test cgroup.

### Real delegated integration test

The ignored test starts only disposable helpers, never moves the caller's shell, and verifies direct lifecycle operations plus active `run`: late-child capture, inherited membership, SIGINT, SIGTERM, normal game exit, rollback, final journal, and removal.

```bash
scripts/test-delegated-cgroup.sh
scripts/test-memory-low.sh
```

The runner creates a transient systemd user service with `Delegate=yes`, `DelegateSubgroup=fenrir-root`, and `MemoryAccounting=yes`, then sets the explicit `FENRIR_REAL_CGROUP_TEST=1` safety gate. The separate leaf lets the delegated parent expose `memory` to test sub-cgroups. Running the ignored test directly without that variable is refused.

### Bounded soak test

The soak runner builds Fenrir, enters the same safe delegated topology, creates only disposable helpers (including a late child), records bounded telemetry, validates RSS/file-descriptor/queue/file-size limits, terminates the target, waits for rollback, and checks the exact completed journal PID.

```bash
scripts/test-soak.sh --duration 60
scripts/test-soak.sh --duration 3600
```

The one-minute form is the CI smoke mode; the one-hour form is opt-in manual validation. Neither uses the caller's shell as the target.

### Opt-in compatibility scripts

`scripts/test-environment.sh`, `test-container.sh`, `test-systemd-delegation.sh`, `test-apparmor.sh`, and `test-selinux.sh` detect applicability, skip clearly when unavailable, avoid permanent policy changes, and emit sanitized JSON status lines. The systemd test delegates only a disposable user service; LSM scripts perform detection unless the operator supplies an external confined harness.

## Next milestone

Collect more opt-in V1 reports from containers, nested namespaces, SELinux/AppArmor enforcement, and non-systemd systems; add explicit corpus migration tooling for any future V2; measure long-running compaction latency; and calibrate `memory.low` candidates against real game/iGPU workloads. `memory.min`, `memory.high`, `memory.max`, freeze, and kill remain out of scope.

## License

[MIT](LICENSE)

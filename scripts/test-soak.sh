#!/usr/bin/env bash
set -euo pipefail

duration=60
if [[ ${1:-} == "--duration" ]]; then
  duration=${2:-}
fi
if [[ ! $duration =~ ^[0-9]+$ ]] || (( duration < 1 )); then
  echo "usage: $0 --duration SECONDS" >&2
  exit 2
fi

cargo_command=cargo
if [[ -n ${CARGO_HOME:-} && -x ${CARGO_HOME}/bin/cargo ]]; then
  cargo_command=${CARGO_HOME}/bin/cargo
fi

if [[ ${FENRIR_SOAK_DELEGATED:-0} != 1 ]]; then
  command -v systemd-run >/dev/null 2>&1 || { echo "systemd-run is required" >&2; exit 1; }
  "$cargo_command" build --quiet
  systemd_args=(
    --user
    --wait
    --pipe
    --collect
    --quiet
    --same-dir
    --property=Type=exec
    --property=Delegate=yes
    --property=DelegateSubgroup=fenrir-root
    --property=MemoryAccounting=yes
    --setenv=FENRIR_SOAK_DELEGATED=1
  )
  [[ -z ${PATH:-} ]] || systemd_args+=(--setenv="PATH=$PATH")
  [[ -z ${RUSTUP_HOME:-} ]] || systemd_args+=(--setenv="RUSTUP_HOME=$RUSTUP_HOME")
  [[ -z ${CARGO_HOME:-} ]] || systemd_args+=(--setenv="CARGO_HOME=$CARGO_HOME")
  exec systemd-run "${systemd_args[@]}" "$0" --duration "$duration"
fi

temporary=$(mktemp -d)
target_pid=""
runtime_pid=""
cleanup() {
  [[ -z $runtime_pid ]] || kill "$runtime_pid" 2>/dev/null || true
  [[ -z $target_pid ]] || kill "$target_pid" 2>/dev/null || true
  [[ -z $runtime_pid ]] || wait "$runtime_pid" 2>/dev/null || true
  [[ -z $target_pid ]] || wait "$target_pid" 2>/dev/null || true
  rm -rf "$temporary"
}
trap cleanup EXIT

config="$temporary/soak.toml"
telemetry="$temporary/soak.ftl"
cat >"$config" <<'EOF'
[cgroup]
mode = "active"
attach_descendants = true

[cgroup.controllers]
memory = true
cpu = false
io = false
pids = false

[cgroup.experimental]
allow_process_move = true
allow_subtree_control_write = false

[runtime]
active_enabled = true
shutdown_timeout_seconds = 10

[runtime.experimental]
allow_active_run = true

[telemetry]
enabled = true
sample_interval_ms = 250
max_samples_in_memory = 300
max_file_size_mb = 64
flush_interval_seconds = 2
EOF

sh -c "(sleep 1; sleep $((duration + 2))) & wait" &
target_pid=$!
soak_target_pid=$target_pid

target/debug/fenrir --config "$config" run --pid "$target_pid" --cgroup-mode active &
runtime_pid=$!

target/debug/fenrir --config "$config" telemetry record \
  --pid "$target_pid" \
  --duration "$duration" \
  --output "$telemetry"

kill "$target_pid" 2>/dev/null || true
wait "$target_pid" 2>/dev/null || true
target_pid=""

deadline=$((SECONDS + 15))
while kill -0 "$runtime_pid" 2>/dev/null; do
  if (( SECONDS >= deadline )); then
    echo "runtime did not finish rollback within 15 seconds" >&2
    exit 1
  fi
  sleep 0.1
done
wait "$runtime_pid"
runtime_pid=""

target/debug/fenrir --config "$config" telemetry analyze "$telemetry"

read -r first_rss last_rss first_files last_files max_event_q max_mutation_q < <(
  awk '
    function value(name, i, pair) {
      for (i = 1; i <= NF; i++) {
        split($i, pair, "=")
        if (pair[1] == name) return pair[2]
      }
      return 0
    }
    NR == 1 { first_rss=value("self_rss"); first_files=value("open_files") }
    { last_rss=value("self_rss"); last_files=value("open_files");
      event_q=value("event_q"); mutation_q=value("mutation_q");
      if (event_q > max_event_q) max_event_q=event_q;
      if (mutation_q > max_mutation_q) max_mutation_q=mutation_q }
    END { print first_rss, last_rss, first_files, last_files, max_event_q+0, max_mutation_q+0 }
  ' "$telemetry"
)

(( last_rss <= first_rss + 16777216 )) || { echo "Fenrir RSS grew by more than 16 MiB" >&2; exit 1; }
(( last_files <= first_files + 4 )) || { echo "Fenrir file descriptor count grew unexpectedly" >&2; exit 1; }
(( max_event_q <= 128 )) || { echo "event queue exceeded capacity" >&2; exit 1; }
(( max_mutation_q <= 64 )) || { echo "mutation queue exceeded capacity" >&2; exit 1; }
(( $(stat -c %s "$telemetry") <= 67108864 )) || { echo "telemetry exceeded file limit" >&2; exit 1; }

target/debug/fenrir session list | grep "rollback=Complete pid=$soak_target_pid" >/dev/null
echo "soak passed: duration=${duration}s rss=${first_rss}->${last_rss} files=${first_files}->${last_files}"

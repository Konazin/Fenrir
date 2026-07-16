#!/usr/bin/env bash
set -euo pipefail

LABEL="${1:?usage: validate-vm-matrix.sh LABEL [SECONDS] [OUTPUT.tsv]}"
DURATION="${2:-60}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUTPUT="${3:-$ROOT/docs/vm-validation/$LABEL.tsv}"
DAEMON="$ROOT/target/release/fenrir"
UI="$ROOT/ui/src-tauri/target/release/fenrir-qa-ui"
CLIENT="$ROOT/ui/scripts/ipc-request.mjs"
mkdir -p "$(dirname "$OUTPUT")"

cleanup() {
  kill "${UI_PID:-}" "${DAEMON_PID:-}" 2>/dev/null || true
  wait "${UI_PID:-}" "${DAEMON_PID:-}" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

"$DAEMON" daemon >"/tmp/fenrir-vm-$LABEL-daemon.log" 2>&1 & DAEMON_PID=$!
for _ in $(seq 1 100); do
  test -S "${XDG_RUNTIME_DIR:-/tmp/fenrir-$(id -u)}/fenrir/fenrir.sock" && break
  sleep 0.05
done

printf 'phase\tsecond\tdaemon_rss_kib\tdaemon_cpu\tdaemon_fds\tui_rss_kib\tui_cpu\tui_fds\tmem_available\tswap_used\tpsi_some\tevent_queue\tpoll_hint_ms\toom_events\toom_kill_events\tsnapshot_scan_ms\tdaemon_reported_cpu\tdaemon_reported_fds\n' >"$OUTPUT"

sample_phase() {
  local phase="$1" ui_argument="${2:-}"
  if test -n "$ui_argument"; then
    "$UI" "$ui_argument" >"/tmp/fenrir-vm-$LABEL-$phase-ui.log" 2>&1 & UI_PID=$!
  elif test "$phase" = open; then
    "$UI" >"/tmp/fenrir-vm-$LABEL-$phase-ui.log" 2>&1 & UI_PID=$!
  else
    UI_PID=
  fi
  for second in $(seq 1 "$DURATION"); do
    fields="$(node "$CLIENT" '{"type":"GetSnapshot"}' 'data.memory_available_bytes,data.swap_used_bytes,data.psi_some_avg10,data.event_queue_len,data.oom_events,data.oom_kill_events,data.snapshot_scan_duration_ms,data.fenrir_cpu_percent,data.fenrir_open_files')"
    IFS=$'\t' read -r available swap psi queue oom oom_kill scan_ms reported_cpu reported_fds <<<"$fields"
    daemon_rss="$(ps -o rss= -p "$DAEMON_PID" | tr -d ' ')"
    daemon_cpu="$(ps -o %cpu= -p "$DAEMON_PID" | tr -d ' ')"
    daemon_fds="$(find "/proc/$DAEMON_PID/fd" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)"
    if test -n "${UI_PID:-}"; then
      ui_rss="$(ps -o rss= -p "$UI_PID" | tr -d ' ')"; ui_cpu="$(ps -o %cpu= -p "$UI_PID" | tr -d ' ')"; ui_fds="$(find "/proc/$UI_PID/fd" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)"
    else
      ui_rss=0; ui_cpu=0; ui_fds=0
    fi
    poll_hint=0; test "$phase" = open && poll_hint=1000; test "$phase" = hidden && poll_hint=10000
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$phase" "$second" "$daemon_rss" "$daemon_cpu" "$daemon_fds" "$ui_rss" "$ui_cpu" "$ui_fds" "$available" "$swap" "$psi" "$queue" "$poll_hint" "$oom" "$oom_kill" "$scan_ms" "$reported_cpu" "$reported_fds" >>"$OUTPUT"
    sleep 1
  done
  if test -n "${UI_PID:-}"; then kill "$UI_PID"; wait "$UI_PID" 2>/dev/null || true; UI_PID=; fi
}

sample_phase daemon-only
sample_phase open
sample_phase hidden --hidden
sample_phase interface-exited
echo "$OUTPUT"

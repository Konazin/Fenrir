#!/usr/bin/env bash
set -euo pipefail

DURATION="${1:-600}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DAEMON="$ROOT/target/release/fenrir"
UI="$ROOT/ui/src-tauri/target/release/fenrir-qa-ui"
CLIENT="$ROOT/ui/scripts/ipc-request.mjs"
RESULT="${2:-$ROOT/docs/game-ready-measurement.tsv}"

for executable in "$DAEMON" "$UI"; do
  test -x "$executable" || { echo "missing executable: $executable" >&2; exit 1; }
done

cleanup() {
  node "$CLIENT" '{"type":"StopRuntime"}' >/dev/null 2>&1 || true
  kill "${UI_PID:-}" "${GAME_PID:-}" "${DAEMON_PID:-}" 2>/dev/null || true
  wait "${UI_PID:-}" "${GAME_PID:-}" "${DAEMON_PID:-}" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

"$DAEMON" daemon > /tmp/fenrir-measure-daemon.log 2>&1 & DAEMON_PID=$!
for _ in $(seq 1 100); do
  test -S "${XDG_RUNTIME_DIR:-/tmp/fenrir-$(id -u)}/fenrir/fenrir.sock" && break
  sleep 0.05
done
sleep "$((DURATION + 30))" & GAME_PID=$!
node "$CLIENT" "{\"type\":\"StartSession\",\"pid\":$GAME_PID,\"preset\":\"Safe\",\"confirmation\":null}" >/tmp/fenrir-measure-start.json
"$UI" > /tmp/fenrir-measure-ui.log 2>&1 & UI_PID=$!

printf 'second\tdaemon_rss_kib\tdaemon_cpu_percent\tdaemon_fds\tui_rss_kib\tui_cpu_percent\tui_fds\tevent_queue\tcaptured_ms\n' > "$RESULT"
for second in $(seq 0 "$DURATION"); do
  snapshot_fields="$(node "$CLIENT" '{"type":"GetSnapshot"}' 'data.event_queue_len,data.captured_unix_millis')"
  daemon_rss="$(ps -o rss= -p "$DAEMON_PID" | tr -d ' ')"
  daemon_cpu="$(ps -o %cpu= -p "$DAEMON_PID" | tr -d ' ')"
  ui_rss="$(ps -o rss= -p "$UI_PID" | tr -d ' ')"
  ui_cpu="$(ps -o %cpu= -p "$UI_PID" | tr -d ' ')"
  daemon_fds="$(find "/proc/$DAEMON_PID/fd" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)"
  ui_fds="$(find "/proc/$UI_PID/fd" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)"
  IFS=$'\t' read -r event_queue captured <<< "$snapshot_fields"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$second" "$daemon_rss" "$daemon_cpu" "$daemon_fds" "$ui_rss" "$ui_cpu" "$ui_fds" "$event_queue" "$captured" >> "$RESULT"
  test "$second" -eq "$DURATION" || sleep 1
done

node "$CLIENT" '{"type":"StopRuntime"}' >/dev/null
sleep 2
echo "$RESULT"

#!/usr/bin/env bash
set -euo pipefail

if ! command -v systemd-run >/dev/null 2>&1 || [[ ! -d /run/systemd/system ]]; then
  printf '{"script":"test-systemd-delegation","status":"skipped","reason":"systemd unavailable","permanent_changes":false}\n'
  exit 0
fi
"$(dirname "$0")/test-delegated-cgroup.sh"
printf '{"script":"test-systemd-delegation","status":"passed","scope":"disposable user service","permanent_changes":false}\n'

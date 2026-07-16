#!/usr/bin/env bash
set -euo pipefail

if [[ ! -r /sys/module/apparmor/parameters/enabled ]] || ! grep -q 'Y' /sys/module/apparmor/parameters/enabled; then
  printf '{"script":"test-apparmor","status":"skipped","reason":"AppArmor unavailable","permanent_changes":false}\n'
  exit 0
fi
binary=target/debug/fenrir
[[ -x $binary ]] || cargo build --quiet
"$binary" environment inspect
printf '{"script":"test-apparmor","status":"passed","test":"profile detection only","policy_modified":false}\n'

#!/usr/bin/env bash
set -euo pipefail

if [[ ! -d /sys/fs/selinux ]]; then
  printf '{"script":"test-selinux","status":"skipped","reason":"SELinux unavailable","permanent_changes":false}\n'
  exit 0
fi
binary=target/debug/fenrir
[[ -x $binary ]] || cargo build --quiet
"$binary" environment inspect
printf '{"script":"test-selinux","status":"passed","test":"state detection only","policy_modified":false}\n'

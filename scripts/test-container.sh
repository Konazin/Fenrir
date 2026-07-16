#!/usr/bin/env bash
set -euo pipefail

if [[ ! -e /.dockerenv && ! -e /run/.containerenv ]] && ! grep -Eq 'docker|kubepods|libpod|lxc' /proc/1/cgroup 2>/dev/null; then
  printf '{"script":"test-container","status":"skipped","reason":"no recognized container runtime","permanent_changes":false}\n'
  exit 0
fi
binary=target/debug/fenrir
[[ -x $binary ]] || cargo build --quiet
"$binary" environment inspect
printf '{"script":"test-container","status":"passed","test":"read-only detection","permanent_changes":false}\n'

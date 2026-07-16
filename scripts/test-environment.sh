#!/usr/bin/env bash
set -euo pipefail

binary=target/debug/fenrir
if [[ ! -x $binary ]]; then
  cargo build --quiet
fi
report=$(mktemp /tmp/fenrir-environment.XXXXXX.json)
rm -f "$report"
cleanup() { rm -f "$report"; }
trap cleanup EXIT

"$binary" environment inspect
"$binary" environment export --output "$report"
"$binary" corpus validate
printf '{"script":"test-environment","status":"passed","report_private":true,"permanent_changes":false}\n'

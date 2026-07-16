#!/usr/bin/env bash
set -euo pipefail

if ! command -v systemd-run >/dev/null 2>&1 || [[ ! -d /run/systemd/system ]]; then
  printf '{"script":"test-memory-low","status":"skipped","reason":"systemd unavailable","permanent_changes":false}\n'
  exit 0
fi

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
  --setenv=FENRIR_REAL_CGROUP_TEST=1
)
[[ -z ${PATH:-} ]] || systemd_args+=(--setenv="PATH=$PATH")
[[ -z ${RUSTUP_HOME:-} ]] || systemd_args+=(--setenv="RUSTUP_HOME=$RUSTUP_HOME")
[[ -z ${CARGO_HOME:-} ]] || systemd_args+=(--setenv="CARGO_HOME=$CARGO_HOME")

cargo_command=cargo
if [[ -n ${CARGO_HOME:-} && -x ${CARGO_HOME}/bin/cargo ]]; then
  cargo_command=${CARGO_HOME}/bin/cargo
fi

systemd-run "${systemd_args[@]}" "$cargo_command" test --test delegated_cgroup \
  memory_low_apply_verify_restore_in_real_delegated_cgroup -- --ignored --exact --nocapture
printf '{"script":"test-memory-low","status":"passed","scope":"disposable delegated cgroup","permanent_changes":false}\n'

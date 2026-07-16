#!/usr/bin/env bash
set -euo pipefail

if ! command -v systemd-run >/dev/null 2>&1; then
  echo "systemd-run is required" >&2
  exit 1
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

exec systemd-run "${systemd_args[@]}" "$cargo_command" test --test delegated_cgroup -- --ignored --nocapture

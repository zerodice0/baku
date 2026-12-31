#!/bin/bash
# tear/check.sh: the CI-style tear gate. Runs every tear-pbt property (cargo test in tear/, 100
# cases each; PBT_PROFILE=nightly for 1000) and a short model-based budget of every GPU-free test
# (tear/run.sh --runs 20 --time 4m). Exit 0 only when both pass. Fits a 10-minute tool call.
#   tear/check.sh                         # includes pbt_lint, mbt_lint and the lint host
#   tear/check.sh --lint                  # focused stress run, no time limit
#   tear/check.sh --blackbox [--bin-dir DIR]  # zero-internal-dep black-box suite (tear/blackbox)
#   tear/check.sh --farm-seams            # black-box farm tracks
#   MBT_RUNS=50 MBT_TIME=8m tear/check.sh
# Set BA_TEAR_BIN_DIR to reuse a Blood host installation. Rust comparison tests use RUST_BA
# and RUST_DAEMON from an older installation.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH=$HOME/.cargo/bin:$PATH
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target}
export CARGO_NET_GIT_FETCH_WITH_CLI=true
# Failures found here are not saved for the next run: fix them, keep their regression test.
export PBT_FAILURE_DIR=${PBT_FAILURE_DIR:-none}
if [ "${1:-}" = --blackbox ]; then
  shift
  exec tear/run-blackbox.sh "$@"
fi
if [ "${1:-}" = --farm-seams ]; then
  shift
  exec tear/run-blackbox.sh --track t22_farm_topology --track t23_farm_scheduling --track t24_farm_cas_sync --track t25_farm_cloud_broker --track t26_farm_chaos_monkey "$@"
fi
if [ "${1:-}" = --lint ]; then
  # Keep the native history count independent of the property stress budget.
  PBT_MAX_RUNS=${LINT_CASES:-200} cargo test --manifest-path tear/Cargo.toml --test pbt_lint
  PBT_MAX_RUNS=${MBT_RUNS:-100} cargo test --manifest-path tear/Cargo.toml --test mbt_lint
  exec tear/run.sh --test lint --weight Finish=0 --runs "${MBT_RUNS:-100}"
fi
bin_dir="${BA_TEAR_BIN_DIR:-}"
if [ -z "$bin_dir" ]; then
  CARGO_LOCKED=true ./tools/build-blood-host.sh --out "$CARGO_TARGET_DIR/blood-host"
  bin_dir="$CARGO_TARGET_DIR/blood-host/bin"
fi
if [ ! -x "$bin_dir/ba" ] || [ ! -x "$bin_dir/ba-daemon" ]; then
  echo "tear/check.sh: expected executable ba and ba-daemon in $bin_dir" >&2
  exit 2
fi
export BA_TEAR_BIN_DIR="$(cd "$bin_dir" && pwd)"
cargo test --manifest-path tear/Cargo.toml -- --test-threads=4
exec tear/run.sh --runs "${MBT_RUNS:-20}" --time "${MBT_TIME:-4m}"

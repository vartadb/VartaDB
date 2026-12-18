#!/usr/bin/env bash
set -euo pipefail

# Portable noninteractive M16-A Raft-rs qualification runner (Linux / macOS / WSL2 / Cloud CI)
PROFILE="${1:-quick}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${ROOT_DIR}/../target-m16a-raftrs}"
export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}"
LOG_DIR="${M16A_LOG_DIR:-${ROOT_DIR}/artifacts/m16a_qual}"
mkdir -p "${LOG_DIR}"

run_with_awake() {
  if command -v caffeinate >/dev/null 2>&1; then
    caffeinate -i "$@"
  else
    "$@"
  fi
}

echo "[M16-A] profile=${PROFILE} target_dir=${CARGO_TARGET_DIR} os=$(uname -s) arch=$(uname -m)"

cd "${ROOT_DIR}"
cargo fmt --all -- --check
cargo clippy -p varta-consensus --all-targets --all-features -- -D warnings
python3 scripts/validate_governance.py --ci

case "${PROFILE}" in
  quick)
    cargo test -p varta-consensus --all-features --tests
    ;;
  bench)
    for rep in 1 2 3; do
      echo "--- Benchmark Repetition ${rep} ---"
      run_with_awake cargo run --release -p varta-consensus --example m16a_bench_soak -- --mode bench --ops 250 | tee "${LOG_DIR}/bench_rep${rep}.log"
    done
    ;;
  soak)
    SOAK_STABLE_SECS="${SOAK_STABLE_SECS:-3600}"
    SOAK_DISRUPT_SECS="${SOAK_DISRUPT_SECS:-900}"
    run_with_awake cargo run --release -p varta-consensus --example m16a_bench_soak -- --mode soak --duration-secs "${SOAK_STABLE_SECS}" | tee "${LOG_DIR}/soak_stable.log"
    run_with_awake cargo run --release -p varta-consensus --example m16a_bench_soak -- --mode soak --duration-secs "${SOAK_DISRUPT_SECS}" --disrupt | tee "${LOG_DIR}/soak_disrupt.log"
    ;;
  full)
    cargo test --workspace --no-default-features
    cargo test --workspace --all-features
    cargo build --workspace --release
    cargo test -p varta-consensus --all-features --tests
    ;;
  *)
    echo "Unknown profile: ${PROFILE}. Expected: quick | bench | soak | full" >&2
    exit 2
    ;;
esac

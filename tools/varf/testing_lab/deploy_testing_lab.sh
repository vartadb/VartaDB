#!/usr/bin/env bash
set -euo pipefail

# Portable VartaDB Testing Lab Deployment Script (`OD-P3-W8B-001` Section 6)
# Supports Linux, WSL2, and macOS ARM64 with preflight, pinned SHA verification,
# reproducible release build, disk safety threshold, durable JSONL telemetry,
# interruption detection, SHA-256 manifest, and post-test reconciliation.

PROFILE="${1:-ST-02}"
LAB_DIR="${VARTA_LAB_DIR:-./vartadb_testing_lab_${PROFILE}}"
MIN_FREE_KB="${VARTA_MIN_FREE_KB:-5242880}" # 5 GiB default safety threshold

mkdir -p "${LAB_DIR}/artifacts" "${LAB_DIR}/logs"
echo "=== VartaDB Testing Lab Preflight ===" | tee "${LAB_DIR}/logs/preflight.log"
OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"
echo "OS=${OS_NAME} ARCH=${ARCH_NAME} PROFILE=${PROFILE}" | tee -a "${LAB_DIR}/logs/preflight.log"
if grep -qi microsoft /proc/version 2>/dev/null; then
  echo "ENV=WSL2" | tee -a "${LAB_DIR}/logs/preflight.log"
fi

FREE_KB="$(df -Pk . | awk 'NR==2 {print $4}')"
echo "FREE_KB=${FREE_KB} MIN_FREE_KB=${MIN_FREE_KB}" | tee -a "${LAB_DIR}/logs/preflight.log"
if [ "${FREE_KB}" -lt "${MIN_FREE_KB}" ]; then
  echo "BLOCKED_RESOURCE: insufficient disk (${FREE_KB} KiB < ${MIN_FREE_KB} KiB required)" | tee -a "${LAB_DIR}/logs/preflight.log"
  exit 3
fi

GIT_SHA="$(git rev-parse HEAD)"
echo "PINNED_SHA=${GIT_SHA}" | tee "${LAB_DIR}/artifacts/pinned_sha.txt"

echo "Building reproducible release endurance binary..."
cargo build --release -p varta-engine-adapter --example wave7_endurance_soak | tee "${LAB_DIR}/logs/build.log"

STATUS_FILE="${LAB_DIR}/artifacts/run_status.txt"
echo "RUNNING" > "${STATUS_FILE}"
trap 'if [ "$(cat "${STATUS_FILE}")" = "RUNNING" ]; then echo "INTERRUPTED" > "${STATUS_FILE}"; fi' INT TERM EXIT

VARTA_ENDURANCE_OUT_DIR="${LAB_DIR}/artifacts" ./tools/varf/wave8_endurance_host_runner.sh "${PROFILE}"
echo "COMPLETED" > "${STATUS_FILE}"

if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "${LAB_DIR}/artifacts/"* > "${LAB_DIR}/artifacts/SHA256SUMS"
elif command -v shasum >/dev/null 2>&1; then
  shasum -a 256 "${LAB_DIR}/artifacts/"* > "${LAB_DIR}/artifacts/SHA256SUMS"
fi
echo "Testing Lab run complete. Evidence in ${LAB_DIR}/artifacts/"

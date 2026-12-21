#!/usr/bin/env bash
set -euo pipefail

# Portable Linux / macOS dedicated-host endurance runner (`OD-P3-W8-001` Section 9).
# Persists JSONL metrics and preflight state outside ephemeral test processes.

PROFILE="${1:-ST-02}"
OUT_DIR="${VARTA_ENDURANCE_OUT_DIR:-./artifacts/endurance/${PROFILE}}"
mkdir -p "${OUT_DIR}"

echo "=== VartaDB Wave 8 Endurance Preflight (${PROFILE}) ==="
df -h . | tee "${OUT_DIR}/preflight_disk.txt"
uname -a | tee "${OUT_DIR}/preflight_host.txt"

case "${PROFILE}" in
  ST-02) DURATION_SECS=3600 ;;
  ST-03) DURATION_SECS=21600 ;;
  ST-04) DURATION_SECS=86400 ;;
  ST-05) DURATION_SECS=259200 ;;
  ST-06) DURATION_SECS=604800 ;;
  ST-07) DURATION_SECS=2592000 ;;
  S08)   DURATION_SECS=300; export VARTA_ENDURANCE_S08_DOCS=1000000 ;;
  *)
    echo "Unknown profile: ${PROFILE}. Expected ST-02..ST-07 or S08." >&2
    exit 2
    ;;
esac

export VARTA_ENDURANCE_PROFILE="${PROFILE}"
export VARTA_ENDURANCE_DURATION_SECS="${VARTA_ENDURANCE_DURATION_SECS:-${DURATION_SECS}}"

echo "Running ${PROFILE} for ${VARTA_ENDURANCE_DURATION_SECS}s -> ${OUT_DIR}/metrics.jsonl"
cargo run --release -p varta-engine-adapter --example wave7_endurance_soak | tee -a "${OUT_DIR}/metrics.jsonl"

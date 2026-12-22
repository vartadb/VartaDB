#!/usr/bin/env bash
set -euo pipefail

# VartaDB Portable Qualification Runner (Stream F — Linux, WSL2, macOS ARM64, GitHub CI)
# Non-privileged; collects zero credentials or secrets.

PROFILE="${1:-smoke}"
TIMEOUT_SECS="${TIMEOUT_SECS:-600}"
OUT_DIR="${OUT_DIR:-artifacts/portable_qual}"
mkdir -p "$OUT_DIR"

OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"
IS_WSL="false"
if grep -qi microsoft /proc/version 2>/dev/null; then
  IS_WSL="true"
fi

SHA="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
BRANCH="$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo unknown)"
RUSTC_VER="$(rustc --version 2>/dev/null || echo missing)"
CARGO_VER="$(cargo --version 2>/dev/null || echo missing)"
FREE_DISK_KB="$(df -Pk . | awk 'NR==2 {print $4}')"

{
  echo "timestamp_utc=$(date -u +%FT%TZ)"
  echo "os=$OS_NAME arch=$ARCH_NAME is_wsl=$IS_WSL"
  echo "branch=$BRANCH sha=$SHA"
  echo "rustc=$RUSTC_VER"
  echo "cargo=$CARGO_VER"
  echo "free_disk_kb=$FREE_DISK_KB"
  echo "profile=$PROFILE timeout_secs=$TIMEOUT_SECS"
} | tee "$OUT_DIR/preflight.txt"

if [ "$FREE_DISK_KB" -lt 524288 ]; then
  echo "ERROR: less than 512 MiB free disk ($FREE_DISK_KB KiB)" | tee -a "$OUT_DIR/preflight.txt"
  exit 2
fi

STATUS="PASS"
LOG_FILE="$OUT_DIR/${PROFILE}.log"
: > "$LOG_FILE"

run_with_timeout() {
  if command -v timeout >/dev/null 2>&1; then
    timeout "$TIMEOUT_SECS" "$@"
  else
    "$@"
  fi
}

case "$PROFILE" in
  smoke)
    run_with_timeout cargo test -p varta-engine-adapter -p vartalab -p varta-observability-proto 2>&1 | tee "$LOG_FILE" || STATUS="FAIL"
    ;;
  wave4-protos)
    run_with_timeout cargo test -p varta-engine-adapter -p vartalab -p varta-observability-proto -p varta-opt-proto -p varta-pgwire-proto -p varta-mysqlwire-proto -p varta-cache-proto -p varta-migrate 2>&1 | tee "$LOG_FILE" || STATUS="FAIL"
    ;;
  m16a-consensus)
    run_with_timeout cargo test -p varta-consensus --all-features --tests 2>&1 | tee "$LOG_FILE" || STATUS="FAIL"
    ;;
  governance)
    run_with_timeout python3 scripts/validate_governance.py --ci 2>&1 | tee "$LOG_FILE" || STATUS="FAIL"
    ;;
  *)
    echo "Unknown profile: $PROFILE (use: smoke | wave4-protos | m16a-consensus | governance)"
    exit 1
    ;;
esac

if command -v shasum >/dev/null 2>&1; then
  LOG_SHA256="$(shasum -a 256 "$LOG_FILE" | awk '{print $1}')"
else
  LOG_SHA256="$(sha256sum "$LOG_FILE" | awk '{print $1}')"
fi

cat > "$OUT_DIR/manifest.json" <<EOF
{
  "schema_version": 1,
  "profile": "$PROFILE",
  "status": "$STATUS",
  "os": "$OS_NAME",
  "arch": "$ARCH_NAME",
  "is_wsl": $IS_WSL,
  "branch": "$BRANCH",
  "sha": "$SHA",
  "rustc": "$RUSTC_VER",
  "free_disk_kb": $FREE_DISK_KB,
  "log_file": "$LOG_FILE",
  "log_sha256": "$LOG_SHA256"
}
EOF

echo "PORTABLE_QUAL status=$STATUS sha256=$LOG_SHA256 manifest=$OUT_DIR/manifest.json"
[ "$STATUS" = "PASS" ]

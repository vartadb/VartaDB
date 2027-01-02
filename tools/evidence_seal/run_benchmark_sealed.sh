#!/usr/bin/env bash
set -euo pipefail

# Reference hardened Track G benchmark wrapper (Wave 89 Track E).
#
# Prevents the historical Wave 88 Track G post-manifest append defect where
# `W88_TRACKG_ALL_PASS` (41 bytes) was appended to `progress.log` AFTER
# `SHA256SUMS.txt` had already been generated.
#
# Strict 8-step ordering:
#   1. Finish workload
#   2. Graceful terminate (wait for child PID before continuing)
#   3. Drain & flush logs (sync log files before sealing)
#   4. Power restore (optional hook; runs BEFORE finalize/seal)
#   5. Finalize all evidence files (including final line of progress.log)
#   6. Generate atomic SHA256SUMS.txt (via immutable_seal.py)
#   7. Write detached validation_result.json, validation_status.txt, validation_receipt.json
#   8. Independent read-only revalidation
#
# Nothing in the EXIT trap ever writes into $RUN_DIR once STEP6_SEALED=1.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SEAL_TOOL="${VARTA_SEAL_TOOL:-$SCRIPT_DIR/immutable_seal.py}"
PYTHON_BIN="${VARTA_PYTHON:-python3}"

RUN_DIR="${BENCH_RUN_DIR:?BENCH_RUN_DIR is required}"
RUN_ID="${BENCH_RUN_ID:-TRACKG_SEALED_$(date -u +%Y%m%dT%H%M%SZ)}"
PROGRESS_LOG="$RUN_DIR/progress.log"
STEP6_SEALED=0
CHILD_PID=""

log_progress() {
  # Hard invariant: never mutate progress.log after Step 6 sealing.
  if [ "$STEP6_SEALED" -eq 1 ]; then
    echo "ERROR: refusing to append to progress.log after Step 6 seal: $*" >&2
    return 1
  fi
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >> "$PROGRESS_LOG"
}

cleanup() {
  local exit_rc=$?
  if [ -n "$CHILD_PID" ] && kill -0 "$CHILD_PID" 2>/dev/null; then
    kill -TERM "$CHILD_PID" 2>/dev/null || true
    wait "$CHILD_PID" 2>/dev/null || true
  fi
  # Never touch $RUN_DIR after Step 6 sealing.
  if [ "$STEP6_SEALED" -eq 0 ] && [ -d "$RUN_DIR" ] && [ "$exit_rc" -ne 0 ]; then
    printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "TRACKG_INTERRUPTED rc=$exit_rc" >> "$PROGRESS_LOG" || true
  fi
  return "$exit_rc"
}
trap cleanup EXIT INT TERM

mkdir -p "$RUN_DIR"
log_progress "TRACKG_START run_id=$RUN_ID"

# Step 1: Finish workload
WORKLOAD_RC=0
if [ -n "${BENCH_CMD:-}" ]; then
  log_progress "STEP1_WORKLOAD_START"
  bash -c "$BENCH_CMD" > "$RUN_DIR/benchmark.log" 2>&1 &
  CHILD_PID=$!
  wait "$CHILD_PID" || WORKLOAD_RC=$?
  CHILD_PID=""
  log_progress "STEP1_WORKLOAD_DONE rc=$WORKLOAD_RC"
else
  log_progress "STEP1_WORKLOAD_SKIPPED_TEMPLATE_MODE"
  printf 'template_mode=true\n' > "$RUN_DIR/benchmark.log"
fi

# Step 2: Graceful terminate (child already reaped above; hook for auxiliary daemons)
if [ -n "${BENCH_TERMINATE_HOOK:-}" ]; then
  bash -c "$BENCH_TERMINATE_HOOK"
fi
log_progress "STEP2_GRACEFUL_TERMINATE_DONE"

# Step 3: Drain & flush logs
"$PYTHON_BIN" - "$RUN_DIR" <<'PY'
import os, pathlib, sys
run_dir = pathlib.Path(sys.argv[1])
for fp in sorted(run_dir.iterdir()):
    if fp.is_file() and not fp.is_symlink():
        with fp.open("rb") as fh:
            os.fsync(fh.fileno())
PY
log_progress "STEP3_DRAIN_FLUSH_DONE"

# Step 4: Power restore (optional hook; MUST execute BEFORE finalizing progress.log)
if [ -n "${BENCH_POWER_RESTORE_HOOK:-}" ]; then
  bash -c "$BENCH_POWER_RESTORE_HOOK" >> "$RUN_DIR/power_restore.log" 2>&1
  log_progress "STEP4_POWER_RESTORE_DONE"
else
  log_progress "STEP4_POWER_RESTORE_SKIPPED"
fi

# Step 5: Finalize ALL evidence files, including terminal status line in progress.log.
STATUS="PASS"
REASON_ARGS=()
if [ "$WORKLOAD_RC" -ne 0 ]; then
  STATUS="FAIL"
  REASON_ARGS+=(--reason "FAIL:benchmark workload exited rc=$WORKLOAD_RC")
  log_progress "TRACKG_FAIL rc=$WORKLOAD_RC"
else
  log_progress "TRACKG_ALL_PASS"
fi

{
  printf 'run_id=%s\n' "$RUN_ID"
  printf 'workload_rc=%s\n' "$WORKLOAD_RC"
  printf 'seal_mode=eight_step_immutable_v1\n'
  printf 'finished_at=%s exit_code=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$WORKLOAD_RC"
} > "$RUN_DIR/provenance.txt"

# Steps 6, 7, 8: Atomic SHA256SUMS.txt, detached validation outputs, read-only revalidation.
SEAL_RC=0
STEP6_SEALED=1
"$PYTHON_BIN" "$SEAL_TOOL" seal "$RUN_DIR" \
  --run-id "$RUN_ID" \
  --status "$STATUS" \
  --required-file progress.log \
  --required-file benchmark.log \
  --required-file provenance.txt \
  --provenance-file provenance.txt \
  ${REASON_ARGS[@]+"${REASON_ARGS[@]}"} \
  --revalidate \
  > /dev/null || SEAL_RC=$?

# No writes to $RUN_DIR or progress.log are permitted beyond this point.
exit "$SEAL_RC"

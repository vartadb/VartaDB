#!/usr/bin/env bash
set -euo pipefail

# Hardened VartaDB endurance run wrapper (Wave 88 Track I).
#
# Strict two-phase sealing invariant:
#   Phase 1: Finalize ALL run artifacts (including provenance.txt with finished_at/exit_code,
#            post_inspect.log, and power_restore.log), then write SHA256SUMS.txt covering
#            every immutable run file (excluding master.key, SHA256SUMS.txt, and Phase 2
#            validation output files). No Phase 1 file is EVER mutated after sealing.
#   Phase 2: Run validate_endurance_run.py with checksum verification enabled, and write
#            separate validation_result.json, validation_status.txt, and
#            validation_receipt.json atomically without touching provenance.txt or
#            SHA256SUMS.txt.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

LAB="${VARTA_ENDURANCE_LAB:-$HOME/vartadb-lab}"
BIN="${VARTA_ENDURANCE_BIN_DIR:-$LAB/binaries}"
S12="${VARTA_ENDURANCE_SHORT_SHA:-8877c1f18d}"
EXPECTED_SOURCE_SHA="${VARTA_ENDURANCE_SOURCE_SHA:-8877c1f18dd61e14d338199cd834122591649c10}"
LOCK_EXP="${VARTA_ENDURANCE_CARGO_LOCK_SHA256:-dfb1a6b18eef78f3720f2e153e87acf20efae95b8a17f7f5f47e177c7fc8e515}"
SOAK_BIN="${VARTA_ENDURANCE_SOAK_BIN:-$BIN/wave7_endurance_soak-$S12}"
SOAK_EXP_SHA="${VARTA_ENDURANCE_SOAK_BIN_SHA256:-cda4528654824f65949955136bf3b4217e51632b1a72c325af00123f64165dfa}"
VARTADB_BIN="${VARTA_ENDURANCE_VARTADB_BIN:-$BIN/vartadb-$S12}"
VALIDATOR_SCRIPT="${VARTA_ENDURANCE_VALIDATOR_SCRIPT:-$SCRIPT_DIR/validate_endurance_run.py}"
PYTHON_BIN="${VARTA_ENDURANCE_PYTHON:-python3}"

PROFILE="${VARTA_ENDURANCE_PROFILE:-ST-03}"
DIRECTIVE="${VARTA_ENDURANCE_DIRECTIVE:-OD-P3-W88-001}"
DURATION_SECS="${VARTA_ENDURANCE_DURATION_SECS:-21600}"
MAX_GAP_SECS="${VARTA_ENDURANCE_MAX_GAP_SECS:-120}"
EXPECTED_SUM="${VARTA_ENDURANCE_EXPECTED_SUM:-100000}"
HEARTBEAT_INTERVAL_SECS="${VARTA_ENDURANCE_HEARTBEAT_INTERVAL_SECS:-30}"
RUN_TAG="${VARTA_ENDURANCE_RUN_TAG:-ST03_RC12_W88}"
RUNS_DIR="${VARTA_ENDURANCE_RUNS_DIR:-$LAB/runs}"
ACTIVE_RUN_ID_FILE="${VARTA_ENDURANCE_ACTIVE_RUN_ID_FILE:-$LAB/active_rc12_ST03_run_id.txt}"
LOCKFILE="${VARTA_ENDURANCE_LOCKFILE:-$LAB/endurance_st03.lock}"

SKIP_POWER_MGMT="${VARTA_ENDURANCE_SKIP_POWER_MGMT:-0}"
SKIP_PGREP_CHECK="${VARTA_ENDURANCE_SKIP_PGREP_CHECK:-0}"
PC="${VARTA_ENDURANCE_POWERCFG_BIN:-/mnt/c/Windows/System32/powercfg.exe}"
PS="${VARTA_ENDURANCE_POWERSHELL_BIN:-/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe}"
KEEP_AWAKE_SCRIPT="${VARTA_ENDURANCE_KEEP_AWAKE_SCRIPT:-$LAB/keep_awake_w83.ps1}"

MAX_SWAP_KIB="${VARTA_ENDURANCE_MAX_SWAP_KIB:-1048576}"
MIN_DISK_KIB="${VARTA_ENDURANCE_MIN_DISK_KIB:-20971520}"
MAX_RSS_KIB="${VARTA_ENDURANCE_MAX_RSS_KIB:-4194304}"
MAX_FD_COUNT="${VARTA_ENDURANCE_MAX_FD_COUNT:-16384}"

sha256_file() {
  local target="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$target" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$target" | awk '{print $1}'
  else
    "$PYTHON_BIN" -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$target"
  fi
}

mkdir -p "$(dirname "$LOCKFILE")" "$RUNS_DIR"

LOCK_DIR=""
acquire_lock() {
  if command -v flock >/dev/null 2>&1; then
    exec 9>"$LOCKFILE"
    if ! flock -n 9; then
      echo "ABORT: another run_endurance.sh holds $LOCKFILE" >&2
      exit 2
    fi
  else
    LOCK_DIR="${LOCKFILE}.d"
    if ! mkdir "$LOCK_DIR" 2>/dev/null; then
      echo "ABORT: another run_endurance.sh holds $LOCK_DIR" >&2
      exit 2
    fi
  fi
}

release_lock() {
  if [ -n "$LOCK_DIR" ] && [ -d "$LOCK_DIR" ]; then
    rmdir "$LOCK_DIR" 2>/dev/null || true
  fi
}

acquire_lock

if [ "$SKIP_PGREP_CHECK" != "1" ] && command -v pgrep >/dev/null 2>&1; then
  SOAK_BASENAME="$(basename "$SOAK_BIN")"
  if pgrep -f "$SOAK_BASENAME" 2>/dev/null | grep -vxF "$$" | grep -vxF "$PPID" >/dev/null 2>&1; then
    echo "ABORT: $SOAK_BASENAME is already running" >&2
    release_lock
    exit 3
  fi
fi

if [ ! -f "$SOAK_BIN" ]; then
  echo "ABORT: soak binary not found: $SOAK_BIN" >&2
  release_lock
  exit 4
fi
if [ ! -f "$VALIDATOR_SCRIPT" ]; then
  echo "ABORT: validator script not found: $VALIDATOR_SCRIPT" >&2
  release_lock
  exit 4
fi

ACTUAL_SHA="$(sha256_file "$SOAK_BIN")"
if [ "$ACTUAL_SHA" != "$SOAK_EXP_SHA" ]; then
  echo "ABORT: soak binary SHA mismatch: $ACTUAL_SHA != $SOAK_EXP_SHA" >&2
  release_lock
  exit 4
fi

TS="$(date -u +%Y%m%dT%H%M%SZ)"
RUN_ID="${VARTA_ENDURANCE_RUN_ID:-${RUN_TAG}_${TS}_${S12}}"
RDIR="$RUNS_DIR/$RUN_ID"
if [ -e "$RDIR" ]; then
  echo "ABORT: run directory already exists: $RDIR" >&2
  release_lock
  exit 5
fi
mkdir -p "$RDIR"
chmod 700 "$RDIR"
printf '%s\n' "$RUN_ID" > "$ACTIVE_RUN_ID_FILE"
printf '%s\n' "$$" > "$RDIR/wrapper.pid"

STOP_FILE_LINUX="$RDIR/stop_keep_awake.flag"
KEEP_AWAKE_PID=""
POWER_RESTORED=0
PHASE1_SEALED=0

restore_power() {
  if [ "$POWER_RESTORED" -eq 1 ]; then
    return 0
  fi
  POWER_RESTORED=1
  if [ "$SKIP_POWER_MGMT" = "1" ]; then
    if [ "$PHASE1_SEALED" -eq 0 ]; then
      echo "SKIPPED_POWER_RESTORE at $(date -u +%Y-%m-%dT%H:%M:%SZ)" >>"$RDIR/power_restore.log"
    fi
    return 0
  fi
  touch "$STOP_FILE_LINUX" || true
  if [ -n "$KEEP_AWAKE_PID" ] && kill -0 "$KEEP_AWAKE_PID" 2>/dev/null; then
    sleep 2
    kill -TERM "$KEEP_AWAKE_PID" 2>/dev/null || true
    wait "$KEEP_AWAKE_PID" 2>/dev/null || true
  fi
  # Never mutate run directory files after Phase 1 sealing.
  if [ "$PHASE1_SEALED" -eq 0 ]; then
    if [ -x "$PC" ] && "$PC" /change monitor-timeout-ac 5 >>"$RDIR/power_restore.log" 2>&1; then
      echo "RESTORED monitor-timeout-ac=5 at $(date -u +%Y-%m-%dT%H:%M:%SZ)" >>"$RDIR/power_restore.log"
    else
      echo "WARN_RESTORE_FAILED at $(date -u +%Y-%m-%dT%H:%M:%SZ)" >>"$RDIR/power_restore.log"
    fi
    if [ -x "$PC" ]; then
      "$PC" /q SCHEME_CURRENT SUB_VIDEO VIDEOIDLE >>"$RDIR/power_restore.log" 2>&1 || true
    fi
  else
    if [ -x "$PC" ]; then
      "$PC" /change monitor-timeout-ac 5 >/dev/null 2>&1 || true
    fi
  fi
}

cleanup() {
  local EXIT_RC=$?
  restore_power
  release_lock
  return "$EXIT_RC"
}
trap cleanup EXIT INT TERM

if [ "$SKIP_POWER_MGMT" = "1" ]; then
  echo "SKIPPED_POWER_MGMT at $(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$RDIR/power_before.txt"
  echo "SKIPPED_POWER_MGMT" > "$RDIR/win_power_events_before.txt"
  echo "SKIPPED_POWER_MGMT" > "$RDIR/power_apply.log"
  echo "SKIPPED_POWER_MGMT" > "$RDIR/keep_awake.log"
  echo "SKIPPED_POWER_MGMT" > "$RDIR/power_requests_active.txt"
  KEEP_AWAKE_SHA="SKIPPED"
else
  STOP_FILE_WIN="$(wslpath -w "$STOP_FILE_LINUX")"
  PS_SCRIPT_WIN="$(wslpath -w "$KEEP_AWAKE_SCRIPT")"
  {
    echo "captured_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    "$PC" /getactivescheme
    "$PC" /q SCHEME_CURRENT SUB_VIDEO VIDEOIDLE
    "$PC" /q SCHEME_CURRENT SUB_SLEEP
    "$PC" /qh SCHEME_CURRENT SUB_BUTTONS LIDACTION
  } > "$RDIR/power_before.txt" 2>&1

  "$PS" -NoProfile -Command "Get-WinEvent -FilterHashtable @{LogName=\"System\"; ProviderName=\"Microsoft-Windows-Kernel-Power\"; Id=506,507} -MaxEvents 15 | Select-Object TimeCreated,Id,Message | Format-List" > "$RDIR/win_power_events_before.txt" 2>&1 || true

  "$PC" /change monitor-timeout-ac 0 > "$RDIR/power_apply.log" 2>&1
  "$PC" /q SCHEME_CURRENT SUB_VIDEO VIDEOIDLE >> "$RDIR/power_apply.log" 2>&1
  "$PS" -NoProfile -ExecutionPolicy Bypass -File "$PS_SCRIPT_WIN" -ParentWaitFileTimeoutSecs $((DURATION_SECS + 3600)) -StopFile "$STOP_FILE_WIN" > "$RDIR/keep_awake.log" 2>&1 &
  KEEP_AWAKE_PID=$!
  echo "$KEEP_AWAKE_PID" > "$RDIR/keep_awake.pid"
  sleep 4
  "$PC" /requests > "$RDIR/power_requests_active.txt" 2>&1 || true
  KEEP_AWAKE_SHA="$(sha256_file "$KEEP_AWAKE_SCRIPT")"
fi

VALIDATOR_SHA="$(sha256_file "$VALIDATOR_SCRIPT")"
WRAPPER_SHA="$(sha256_file "$0")"

MEM_AVAIL_KIB="UNAVAILABLE"
if [ -r /proc/meminfo ]; then
  MEM_AVAIL_KIB="$(awk '/MemAvailable/{print $2; exit}' /proc/meminfo || echo UNAVAILABLE)"
fi
DISK_AVAIL_KIB="$(df -k / | awk 'NR==2{print $4}' || echo 0)"
CPU_MHZ="UNAVAILABLE"
if [ -r /proc/cpuinfo ]; then
  CPU_MHZ="$(awk -F': ' '/cpu MHz/{print $2; exit}' /proc/cpuinfo || echo UNAVAILABLE)"
fi
LOADAVG="UNAVAILABLE"
if [ -r /proc/loadavg ]; then
  LOADAVG="$(cat /proc/loadavg || echo UNAVAILABLE)"
fi

{
  echo "run_id=$RUN_ID"
  echo "directive=$DIRECTIVE"
  echo "source_sha=$EXPECTED_SOURCE_SHA"
  echo "cargo_lock_lf_sha256=$LOCK_EXP"
  echo "binary_path=$SOAK_BIN"
  echo "binary_sha256=$ACTUAL_SHA"
  echo "validator_sha256=$VALIDATOR_SHA"
  echo "wrapper_sha256=$WRAPPER_SHA"
  echo "keep_awake_sha256=$KEEP_AWAKE_SHA"
  echo "profile=$PROFILE"
  echo "duration_secs=$DURATION_SECS"
  echo "seal_mode=two_phase_immutable_v1"
  echo "started_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "host=$(hostname)"
  echo "uname=$(uname -a)"
  echo "keep_awake_pid=${KEEP_AWAKE_PID:-NONE}"
  echo "mem_avail_kib=$MEM_AVAIL_KIB"
  echo "disk_avail_kib=$DISK_AVAIL_KIB"
  echo "cpu_mhz=$CPU_MHZ"
  echo "loadavg=$LOADAVG"
} > "$RDIR/provenance.txt"

VARTA_ENDURANCE_PROFILE="$PROFILE" \
VARTA_ENDURANCE_DURATION_SECS="$DURATION_SECS" \
VARTA_ENDURANCE_DB_DIR="$RDIR/db" \
VARTA_ENDURANCE_KEY_PATH="$RDIR/master.key" \
VARTA_ENDURANCE_ACK_LEDGER_PATH="$RDIR/ack_ledger.csv" \
"$SOAK_BIN" > "$RDIR/soak.log" 2>&1 &
WPID=$!
echo "$WPID" > "$RDIR/worker.pid"

ABORT_RC=0
while kill -0 "$WPID" 2>/dev/null; do
  if [ -r "/proc/$WPID/status" ]; then
    RSS="$(awk '/VmRSS/{print $2; exit}' "/proc/$WPID/status" 2>/dev/null || echo 0)"
  else
    RSS="$(ps -o rss= -p "$WPID" 2>/dev/null | tr -d ' ' || echo 0)"
  fi
  CPU="$(ps -o %cpu= -p "$WPID" 2>/dev/null | tr -d ' ' || echo 0)"
  if [ -d "/proc/$WPID/fd" ]; then
    FD="$(ls "/proc/$WPID/fd" 2>/dev/null | wc -l | tr -d ' ' || echo 0)"
  else
    FD=0
  fi
  DISK="$(df -k / | awk 'NR==2{print $4}' || echo 0)"
  if command -v free >/dev/null 2>&1; then
    SWAP="$(free -k | awk '/Swap/{print $3; exit}' || echo 0)"
  else
    SWAP=0
  fi
  if [ -r /proc/cpuinfo ]; then
    MHZ="$(awk -F': ' '/cpu MHz/{print $2; exit}' /proc/cpuinfo || echo "")"
  else
    MHZ=""
  fi
  if [ -r /proc/loadavg ]; then
    LOAD1="$(awk '{print $1}' /proc/loadavg || echo "")"
  else
    LOAD1=""
  fi
  RSS="${RSS:-0}"
  CPU="${CPU:-0}"
  FD="${FD:-0}"
  DISK="${DISK:-0}"
  SWAP="${SWAP:-0}"
  KA_ALIVE=0
  if [ -n "$KEEP_AWAKE_PID" ] && kill -0 "$KEEP_AWAKE_PID" 2>/dev/null; then KA_ALIVE=1; fi
  NOW="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "{\"ts\":\"$NOW\",\"pid\":$WPID,\"rss_kib\":$RSS,\"cpu_pct\":\"$CPU\",\"fd_count\":$FD,\"disk_avail_kib\":$DISK,\"swap_used_kib\":$SWAP,\"cpu_mhz\":\"$MHZ\",\"load1\":\"$LOAD1\",\"keep_awake_alive\":$KA_ALIVE}" >> "$RDIR/metrics.jsonl"
  echo "$NOW RUNNING pid=$WPID rss_kib=$RSS fd=$FD swap_kib=$SWAP disk_kib=$DISK mhz=$MHZ load1=$LOAD1 keep_awake=$KA_ALIVE" > "$RDIR/heartbeat"
  if [ "$SWAP" -gt "$MAX_SWAP_KIB" ]; then echo "$NOW ABORT swap=$SWAP" >> "$RDIR/abort.log"; kill -TERM "$WPID" 2>/dev/null || true; ABORT_RC=91; break; fi
  if [ "$DISK" -gt 0 ] && [ "$DISK" -lt "$MIN_DISK_KIB" ]; then echo "$NOW ABORT disk=$DISK" >> "$RDIR/abort.log"; kill -TERM "$WPID" 2>/dev/null || true; ABORT_RC=92; break; fi
  if [ "$RSS" -gt "$MAX_RSS_KIB" ]; then echo "$NOW ABORT rss=$RSS" >> "$RDIR/abort.log"; kill -TERM "$WPID" 2>/dev/null || true; ABORT_RC=93; break; fi
  if [ "$FD" -gt "$MAX_FD_COUNT" ]; then echo "$NOW ABORT fd=$FD" >> "$RDIR/abort.log"; kill -TERM "$WPID" 2>/dev/null || true; ABORT_RC=94; break; fi
  sleep "$HEARTBEAT_INTERVAL_SECS"
done

RC=0
wait "$WPID" || RC=$?
[ "$ABORT_RC" -ne 0 ] && RC="$ABORT_RC"
printf '%s\n' "$RC" > "$RDIR/exit_code"

if [ "$SKIP_POWER_MGMT" = "1" ]; then
  echo "SKIPPED_POWER_MGMT" > "$RDIR/win_power_events_after.txt"
else
  "$PS" -NoProfile -Command "Get-WinEvent -FilterHashtable @{LogName=\"System\"; ProviderName=\"Microsoft-Windows-Kernel-Power\"; Id=506,507} -MaxEvents 20 | Select-Object TimeCreated,Id,Message | Format-List" > "$RDIR/win_power_events_after.txt" 2>&1 || true
fi

if [ "$RC" -eq 0 ] && [ -d "$RDIR/db" ] && [ -f "$RDIR/master.key" ]; then
  if [ -x "$VARTADB_BIN" ]; then
    "$VARTADB_BIN" inspect --data-dir "$RDIR/db" --key-file "$RDIR/master.key" > "$RDIR/post_inspect.log" 2>&1 || \
      echo "INSPECT_FALLBACK_CHECK_SOAK_LOG" > "$RDIR/post_inspect.log"
  else
    echo "INSPECT_FALLBACK_MISSING_BINARY" > "$RDIR/post_inspect.log"
  fi
fi

# Finalize power restoration log BEFORE sealing Phase 1 so the EXIT trap never mutates $RDIR.
restore_power

# Finalize provenance.txt BEFORE generating SHA256SUMS.txt.
# Do NOT append VALIDATION_STATUS or any other line to provenance.txt after this line.
echo "finished_at=$(date -u +%Y-%m-%dT%H:%M:%SZ) exit_code=$RC" >> "$RDIR/provenance.txt"

# Phase 1 Seal: write SHA256SUMS.txt atomically covering all immutable run artifacts.
"$PYTHON_BIN" - "$RDIR" <<'PY'
import hashlib, os, pathlib, sys

run_dir = pathlib.Path(sys.argv[1]).resolve()
excluded_names = {
    "SHA256SUMS.txt",
    "master.key",
    "validation_result.json",
    "validation_status.txt",
    "validation_receipt.json",
}

entries = []
for root, dirs, files in os.walk(run_dir):
    root_p = pathlib.Path(root)
    rel_dir = root_p.relative_to(run_dir)
    depth = 0 if str(rel_dir) == "." else len(rel_dir.parts)
    if depth >= 1:
        # Match maxdepth 2 for files (depth 0 = ./file, depth 1 = ./subdir/file).
        dirs[:] = []
    for fname in sorted(files):
        if fname in excluded_names or ".tmp." in fname:
            continue
        fp = root_p / fname
        if not fp.is_file() or fp.is_symlink():
            continue
        rel = fp.relative_to(run_dir).as_posix()
        digest = hashlib.sha256(fp.read_bytes()).hexdigest()
        entries.append((f"./{rel}", digest))

entries.sort(key=lambda item: item[0])
tmp_path = run_dir / f".SHA256SUMS.txt.tmp.{os.getpid()}"
with tmp_path.open("w", encoding="utf-8", newline="\n") as fh:
    for rel, digest in entries:
        fh.write(f"{digest}  {rel}\n")
    fh.flush()
    os.fsync(fh.fileno())
os.replace(tmp_path, run_dir / "SHA256SUMS.txt")
PY
PHASE1_SEALED=1

# Phase 2 Validation: run strict read-only validator and write separate validation outputs.
# Never mutate provenance.txt, SHA256SUMS.txt, or any Phase 1 file.
VAL_TMP="$(mktemp "${TMPDIR:-/tmp}/varta_val_${RUN_ID}_XXXXXX")"
VAL_RC=0
"$PYTHON_BIN" "$VALIDATOR_SCRIPT" \
  "$RDIR" \
  "$EXPECTED_SOURCE_SHA" \
  "$ACTUAL_SHA" \
  "$DURATION_SECS" \
  --max-gap-secs "$MAX_GAP_SECS" \
  --expected-sum "$EXPECTED_SUM" \
  > "$VAL_TMP" || VAL_RC=$?

VAL_STATUS="$("$PYTHON_BIN" - "$RDIR" "$VAL_TMP" "$VAL_RC" "$RUN_ID" "$VALIDATOR_SHA" <<'PY'
import datetime, hashlib, json, os, pathlib, sys

run_dir = pathlib.Path(sys.argv[1])
val_tmp = pathlib.Path(sys.argv[2])
val_rc = int(sys.argv[3])
run_id = sys.argv[4]
validator_sha = sys.argv[5]
valid_statuses = {"PASS", "FAIL", "PARTIAL", "INTERRUPTED"}

raw = val_tmp.read_text(encoding="utf-8", errors="replace")
try:
    obj = json.loads(raw)
    if not isinstance(obj, dict) or obj.get("status") not in valid_statuses:
        raise ValueError("unexpected validator JSON schema")
except Exception as exc:
    obj = {
        "schema_version": 2,
        "status": "FAIL",
        "max_gap_secs": 0.0,
        "reasons": [f"FAIL:validator output parse error (rc={val_rc}): {exc}"],
    }

status = obj["status"]
if val_rc != 0 and status == "PASS":
    status = "FAIL"
    obj["status"] = "FAIL"
    obj.setdefault("reasons", []).append(f"FAIL:validator exited with rc={val_rc} despite PASS payload")

def atomic_write(path: pathlib.Path, content: str) -> str:
    data = content.encode("utf-8")
    tmp = run_dir / f".{path.name}.tmp.{os.getpid()}"
    with tmp.open("wb") as fh:
        fh.write(data)
        fh.flush()
        os.fsync(fh.fileno())
    os.replace(tmp, path)
    return hashlib.sha256(data).hexdigest()

res_text = json.dumps(obj, indent=2) + "\n"
res_sha = atomic_write(run_dir / "validation_result.json", res_text)
status_sha = atomic_write(run_dir / "validation_status.txt", f"{status}\n")

sums_sha = hashlib.sha256((run_dir / "SHA256SUMS.txt").read_bytes()).hexdigest()
prov_sha = hashlib.sha256((run_dir / "provenance.txt").read_bytes()).hexdigest()
receipt = {
    "schema_version": 1,
    "run_id": run_id,
    "status": status,
    "validator_exit_code": val_rc,
    "validated_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "validator_sha256": validator_sha,
    "sha256sums_sha256": sums_sha,
    "provenance_sha256": prov_sha,
    "validation_result_sha256": res_sha,
    "validation_status_sha256": status_sha,
}
atomic_write(run_dir / "validation_receipt.json", json.dumps(receipt, indent=2) + "\n")
print(status)
PY
)"
rm -f "$VAL_TMP"

if [ "$VAL_STATUS" != "PASS" ] || [ "$VAL_RC" -ne 0 ]; then
  exit 1
fi

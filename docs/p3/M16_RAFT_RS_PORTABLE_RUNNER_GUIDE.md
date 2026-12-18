# M16-A Raft-rs Portable Runner & VARF Evidence Guide (`Track H`)

- **Document ID:** `M16-RAFT-RS-PORTABLE-RUNNER-GUIDE`
- **Branch / Worktree:** `p3/m16-a-evidence-hardening` (`/Users/daniel/DEV/VartaDB-wt-m16a-evidence-hardening`)
- **Candidate SHA:** `1242b28923bce36b10af8f5ae7015fd82b8a100b`
- **Windows Notebook Status:** `NOT_YET_AVAILABLE` (All Windows / WSL2 qualification runs remain `NOT_RUN` until hardware is provisioned).

---

## 1. Windows / WSL2 Runner Setup

> [!IMPORTANT]
> The Windows qualification notebook is **not yet available** as of this document. The steps below specify the exact reproducible setup once the Windows/WSL2 runner is online.

### 1.1 WSL2 & Filesystem Placement
1. Install WSL2 with Ubuntu 24.04 LTS (`wsl --install -d Ubuntu-24.04`).
2. **Place both the repository clone and `CARGO_TARGET_DIR` on the WSL2 Linux ext4 filesystem** (e.g., `~/src/VartaDB` and `~/target-m16a`), **never** on `/mnt/c/...` (9P cross-OS filesystem overhead severely degrades `rustc` incremental linking and distorts `fsync` latency).
3. Ensure Windows sleep/hibernation is disabled during `bench` / `soak` runs (`powercfg /change standby-timeout-ac 0` on Windows host, or `systemd-inhibit` in WSL2).

### 1.2 Toolchain & Build Dependencies (Ubuntu/WSL2)
```sh
sudo apt-get update && sudo apt-get install -y \
  build-essential cmake pkg-config clang llvm lld \
  python3 python3-pip git curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
rustup toolchain install stable nightly
cargo install cargo-fuzz cargo-audit cargo-deny
```
- `cmake` and `clang` are required by `aws-lc-sys` (used by `rustls`) and `protobuf-src` (used by `prost-build` / `raft-proto`).
- `nightly` + `cargo-fuzz` are required for Linux ASan/UBSan 900s fuzzing (`C04`: 9 `raft_*.rs` targets).

---

## 2. Portable Qualification Script (`scripts/run_m16a_qual.sh`)

`scripts/run_m16a_qual.sh` is a noninteractive POSIX/Bash runner supporting Linux, macOS, WSL2, and Cloud CI:

```sh
# Quick gate: fmt + clippy + governance + varta-consensus unit/integration/safety tests
CARGO_TARGET_DIR="$HOME/target-m16a" CARGO_PROFILE_DEV_DEBUG=0 \
  ./scripts/run_m16a_qual.sh quick

# Controlled 3-rep release benchmark
CARGO_TARGET_DIR="$HOME/target-m16a" \
  ./scripts/run_m16a_qual.sh bench

# Full soak (3,600s stable + 900s disrupted)
SOAK_STABLE_SECS=3600 SOAK_DISRUPT_SECS=900 \
  CARGO_TARGET_DIR="$HOME/target-m16a" \
  ./scripts/run_m16a_qual.sh soak

# Full workspace validation (no-default-features + all-features + release build)
CARGO_TARGET_DIR="$HOME/target-m16a" CARGO_PROFILE_DEV_DEBUG=0 \
  ./scripts/run_m16a_qual.sh full
```

### Environment Variables & Behavior
- `CARGO_TARGET_DIR`: Isolates build artifacts outside the worktree (default: `${ROOT_DIR}/../target-m16a-raftrs`).
- `CARGO_PROFILE_DEV_DEBUG`: Defaults to `0` to minimize debuginfo disk usage and link time during test runs.
- `M16A_LOG_DIR`: Output directory for raw logs (default: `${ROOT_DIR}/artifacts/m16a_qual`).
- `run_with_awake`: Automatically wraps `bench` and `soak` with `caffeinate -i` on macOS; on Linux/WSL2 runs directly (pair with `systemd-inhibit` or host power settings).
- Every profile enforces `cargo fmt --all -- --check`, `cargo clippy -p varta-consensus --all-targets --all-features -- -D warnings`, and `python3 scripts/validate_governance.py --ci` before executing tests/benchmarks.

---

## 3. Portable VARF Evidence Utilities (`tools/varf/varf.py`)

`tools/varf/varf.py` provides the separate test-control plane CLI for VartaDB:
- **Isolation & Safety:** Rejects production targets and unsafe paths, runs each case in an isolated temporary directory, and handles Windows compatibility (`try: import resource except ImportError: resource = None` at `tools/varf/varf.py:28-31`).
- **Mandatory Evidence Schema (`REQUIRED_RECORD_FIELDS`):** Captures `schema_version`, `requirements`, `test_id`, `case_id`, `git_commit`, `git_dirty`, `source_tree_sha256`, `tool_versions`, `os`, `hardware`, `profile`, `feature_flags`, `seed`, `fixture_sha256`, `command`, `started_utc`, `duration_ms`, `exit_code`, `expected`, `actual`, `status`, `metrics`, `artifact_paths`, `limitations`, `reviewer_identity`, and `reviewer_status`.
- **Governance Validation:** Always run `python3 scripts/validate_governance.py --ci` after any evidence or manifest update to verify `#![forbid(unsafe_code)]`, acyclic workspace dependencies, and `docs/validation_manifest.json` integrity.

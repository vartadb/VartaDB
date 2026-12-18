# Portable Qualification Runner Guide (Stream F)

**Document ID:** `WAVE4B-RUNNER-GUIDE-001`  
**Date:** `2026-12-18`  
**Source Commit:** `59c2cc297a29476b152c79d1bdd211aec080f4f7` (`p3/wave4-qualification`)  
**Runners:** `tools/varf/qual_runner.sh` (Linux, WSL2, macOS ARM64, GitHub CI) & `tools/varf/qual_runner.ps1` (Native Windows)

---

## 1. Design Principles & Zero-Secret Guarantee

1. **Non-Privileged Execution:** Neither `qual_runner.sh` nor `qual_runner.ps1` requires `sudo`, root, or elevated Administrator privileges.
2. **Zero-Secret Guarantee:** Preflight and manifest outputs record only `timestamp_utc`, `os`, `arch`, `is_wsl` (`.sh`), `branch`, `sha`, `rustc`, `cargo` (`.sh`), `free_disk_kb` / `free_bytes`, `profile`, `log_file`, and `log_sha256`. Environment variables, tokens, keys, and credentials are **never** read or written.
3. **Fail-Closed Disk & Timeout Controls:**
   - **Disk Floor:** Enforces `>= 512 MiB` free disk (`524288 KiB` in `.sh`, `536870912 bytes` in `.ps1`). Exits with code `2` before running any build or test if below threshold.
   - **Timeout Control (`.sh`):** Defaults to `TIMEOUT_SECS=600` using GNU `timeout` when available.
4. **SHA-256 Tamper-Evident Manifest:** Every run writes:
   - `artifacts/portable_qual/preflight.txt`
   - `artifacts/portable_qual/<profile>.log`
   - `artifacts/portable_qual/manifest.json` (includes `log_sha256` via `shasum -a 256` / `sha256sum` on POSIX or `Get-FileHash -Algorithm SHA256` on Windows).

---

## 2. Supported Qualification Profiles

| Profile | Command Executed | Scope |
|---|---|---|
| `smoke` | `cargo test -p varta-engine-adapter -p vartalab -p varta-observability-proto` | Fast adapter, 9-profile VartaLab farm, and observability sanity check |
| `wave4-protos` | `cargo test -p varta-engine-adapter -p vartalab -p varta-observability-proto -p varta-opt-proto -p varta-pgwire-proto -p varta-mysqlwire-proto -p varta-cache-proto -p varta-migrate` | Full 8-crate Wave 4 prototype suite (requires `p3/wave4-qualification`) |
| `m16a-consensus` | `cargo test -p varta-consensus --all-features --tests` | Full `M16-A` `raft-rs` consensus suite (`41/41`, incl. Track A3 backpressure) |
| `governance` | `python3 scripts/validate_governance.py --ci` (`python` on Windows) | Zero-build governance, `#![forbid(unsafe_code)]`, acyclic workspace, and manifest check |

---

## 3. Exact Owner Execution Commands

### A. Linux / WSL2 / GitHub CI
```bash
chmod +x tools/varf/qual_runner.sh
TIMEOUT_SECS=900 ./tools/varf/qual_runner.sh smoke
./tools/varf/qual_runner.sh wave4-protos
./tools/varf/qual_runner.sh governance
```

### B. macOS ARM64 (`aarch64-apple-darwin`) — M16-A Equivalence Package
To generate an auditable native `aarch64-apple-darwin` equivalence bundle on an Owner macOS machine with `>= 4 GiB` free disk (on `p3/m16-a-raft-rs-foundation` @ `0ae07a9e46`):
```bash
chmod +x tools/varf/qual_runner.sh
TIMEOUT_SECS=1200 OUT_DIR=artifacts/m16a_macos_equiv ./tools/varf/qual_runner.sh m16a-consensus
cat artifacts/m16a_macos_equiv/manifest.json
```

### C. Native Windows (PowerShell)
```powershell
powershell -ExecutionPolicy Bypass -File tools/varf/qual_runner.ps1 -Profile smoke
powershell -ExecutionPolicy Bypass -File tools/varf/qual_runner.ps1 -Profile wave4-protos
powershell -ExecutionPolicy Bypass -File tools/varf/qual_runner.ps1 -Profile m16a-consensus
powershell -ExecutionPolicy Bypass -File tools/varf/qual_runner.ps1 -Profile governance
Get-Content artifacts/portable_qual/manifest.json
```

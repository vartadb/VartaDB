# Immutable Evidence Sealing Toolkit (Wave 89 Track E)

Reusable 8-step evidence sealing library, CLI, and reference wrapper templates preventing post-manifest append anomalies across VartaDB qualification harnesses.

## Mandatory 8-Step Sealing Order

1. `finish_workload` — Run and complete the workload.
2. `graceful_terminate` — Stop background processes/servers (`SIGTERM`) and wait for exit.
3. `drain_flush_logs` — Drain output streams and `fsync` evidence log files.
4. `power_restore` — Optional hook to restore host power settings **before** finalizing evidence.
5. `finalize_evidence` — Write final metadata, summary lines, and `provenance.txt`.
6. `generate_manifest` — Atomically write `SHA256SUMS.txt` (temp file + `fsync` + `os.replace`).
7. `write_detached_outputs` — Atomically write detached `validation_result.json`, `validation_status.txt`, and hash-bound `validation_receipt.json` without modifying any hashed file.
8. `revalidate_readonly` — Independent read-only revalidation of `SHA256SUMS.txt` and all detached outputs.

## Reconciled Historical Post-Manifest Append Anomalies (Read-Only Verified)

No historical archives under `docs/p3/wave80..88/` were modified. Each anomaly is a proven exact-prefix match where the wrapper appended a final status or graceful-shutdown line **after** generating `SHA256SUMS.txt`:

| Anomaly | Archived Path (Read-Only) | Manifest Expected SHA-256 | Actual Full SHA-256 | Prefix Match | Appended After Manifest | Violated Step |
|---|---|---|---|---|---|---|
| **ST-03 `provenance.txt`** | `docs/p3/wave88/logs/st03_w84_original/provenance.txt` | `7f4dd45649104fcfb663d9fe850c655ba861456c2f34dd3d6cd1d9a7275c16a3` | `18741e6ecec133eb2859c9359e66bcfacc6832e77ba1ec49623a88ecc081e15b` | `970 / 1017` B | `47` B: `VALIDATION_STATUS=PASS at 2026-12-30T05:58:50Z\n` | Step 7 mutated Step 5 file |
| **Track G `progress.log`** | `docs/p3/wave88/logs/vdql01_trackg/progress.log` | `f36c7ce55b3f71aa482d6702814b00097d0100252a8a241b3aaf9e8eeeb60760` | `576cbc36156c4f2364c65022fbc6723509b50fbd90a1bf4be52dbb7ddbf803d9` | `1880 / 1921` B | `41` B: `2026-12-30T15:32:17Z W88_TRACKG_ALL_PASS\n` | Step 7 mutated Step 5 file |
| **G6a `vartadb_server_phase2.log`** (W80 `52301780261` & W88 `52775136124`) | `docs/p3/wave80/logs/g6a_52301780261/go-client-qual-evidence-hardened/vartadb_server_phase2.log` | `a2a59048501abf77a7dd6d5eb05026ed1b3fa198f57dc5597311f18f1284c428` | `cbe1aead64932ee13af91285c5488c1b5ddca7cd71dc6ea2fba7fba8d4ead23a` | `235 / 411` B | `176` B: `VartaDB received SIGTERM; initiating graceful shutdown (timeout=10s)\nVartaDB shutdown complete: http_drained=1 http_forced=0 http_clean=true pg_drained=3 pg_forced=0 engines=1\n` | Steps 2 & 3 ran after Step 6 |

Note on `st03_w84_original/`: the archived macOS log directory contains 16 of the 21 manifest entries (the 5 `db/*` files remained on `VDQL-01`); 15/16 archived entries verify `OK`, and `provenance.txt` is the sole mismatch. For Track G (`17/18 OK`) and G6a (`8/9 OK` in both W80 and W88 archives), all other manifest entries verify `OK`.

## Files

- `immutable_seal.py` — Reusable library and CLI (`manifest`, `seal`, `revalidate`).
- `run_benchmark_sealed.sh` — Hardened Track G reference wrapper preventing post-seal appends to `progress.log`.
- `seal_g6a_evidence.py` — Hardened G6a Phase 2 reference wrapper enforcing graceful `SIGTERM` exit and `fsync` before sealing `vartadb_server_phase2.log`.
- `test_immutable_seal.py` — Positive and negative unit/integration test suite.

## Usage

```sh
# Seal a finalized evidence directory and immediately revalidate read-only:
python3 tools/evidence_seal/immutable_seal.py seal ./run_dir \
  --run-id MY_RUN_001 --status PASS --revalidate

# Independently revalidate a sealed run directory (read-only):
python3 tools/evidence_seal/immutable_seal.py revalidate ./run_dir \
  --expected-run-id MY_RUN_001
```

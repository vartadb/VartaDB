# VartaDB Operator Runbook (Phase 2.5)

This runbook covers operational diagnostics, recovery procedures, and fail-closed safety guarantees for VartaDB (including `GroupCommitter` WAL batching, `VDBS` v2 segments, `HybridBlockCache`, enterprise audit chains, and guarded mutations).

---

## 1. Health vs Readiness Endpoints

- `GET /v1/health`: Process liveness probe. Returns `200 OK` while the HTTP server process is alive.
- `GET /v1/ready`: Readiness probe. Reflects engine availability; check this before routing client traffic after startup or recovery.

---

## 2. Incident Response Procedures

### A. Disk Full (`StorageError` / `write_disabled`)
**Symptoms:**
- Mutating operations fail with `StorageError` or `Internal` (server logs show disk write/fsync failure).
- Engine transitions to `write_disabled` to prevent unlogged or partially durable writes.

**Action:**
1. Free disk space on the volume hosting `--data-dir` (or expand the volume).
2. Gracefully stop `vartadb serve` (`SIGTERM`/`Ctrl-C`).
3. Verify directory integrity with read-only `vartadb inspect --data-dir ... --key-file ...`.
4. Restart `vartadb serve`. On startup, `DiskJournal::open` replays the manifest, checkpoint, and valid WAL frames; any trailing torn write from the failed `fsync` is safely truncated.

---

### B. `UNKNOWN_COMMIT` (`ErrorCode::UnknownCommit`)
**Symptoms:**
- A transaction commit failed mid-durability (e.g., `fsync` error after WAL write attempt or simulated failpoint) and returned `UNKNOWN_COMMIT`.
- Subsequent writes are blocked (`write_disabled` state) until operator restart/recovery.

**Action:**
1. Do **not** blindly retry the transaction before inspecting state; `UNKNOWN_COMMIT` means durability outcome was ambiguous before the failure boundary.
2. Stop the process, inspect the disk/OS logs, and run `vartadb inspect` or restart `vartadb serve`.
3. After recovery completes, query the target document(s) by `_id` to determine whether the commit landed in the WAL before deciding to re-issue the transaction.

---

### C. Interior WAL / Segment / Manifest Corruption (`ErrorCode::Corruption`)
**Symptoms:**
- Startup or `vartadb inspect` fails with `Corruption` (CRC32 mismatch or AEAD authentication tag failure in a non-trailing frame or checkpoint/manifest).

**Policy (Fail-Closed):**
- VartaDB **never** silently skips or drops interior corrupted records.
- Trailing incomplete writes at the very end of the active WAL are truncated automatically on recovery, but any interior corruption halts startup.

**Action:**
1. Preserve the damaged `--data-dir` copy for forensic analysis.
2. Provision a clean target directory and restore from the latest verified encrypted backup:
   ```sh
   vartadb restore \
     --backup-dir <verified-backup-dir> \
     --backup-key-file <backup-key> \
     --target-dir <new-data-dir> \
     --target-key-file <new-master-key>
   ```
3. Point `vartadb serve` to `<new-data-dir>` and `<new-master-key>`.

---

### D. Encryption Key Loss or Permission Errors
**Symptoms:**
- Startup fails with `Unauthorized` or `InvalidQuery` / `StorageError` when loading `--key-file`:
  - Key file missing, wrong 32-byte key, symlinked path, or overly permissive file mode (must be `0o600` on Unix).

**Policy:**
- Without the 32-byte encryption key, encrypted WAL, checkpoint, and manifest data **cannot** be decrypted. There is no backdoor or recovery key escrow in P1.

**Action:**
1. If permissions are wrong (e.g. `0o644`), restore strict permissions (`chmod 600 <key-file>`) and ensure the path is not a symlink.
2. If the key file was permanently lost, restore from an encrypted backup whose separate `--backup-key-file` is available.

---

### E. Query or Transaction Timeouts (`DeadlineExceeded` / `Cancelled`)
**Symptoms:**
- Queries or transactions fail with `DeadlineExceeded`, `ResourceExhausted`, or `Cancelled`.

**Action:**
1. Check whether the query is performing a full `CollectionScan` instead of `PrimaryKeyLookup` or `IndexRangeScan` using `explain <query>`.
2. Create an appropriate single-field scalar index (`create index <collection>.<field>`) for frequent range/equality filters.
3. Reduce transaction write-set size or keep interactive transactions short to avoid hitting transaction bounds or snapshot GC limits.
4. For typed query contracts (`S06`), inspect `ContractExecutionStats` (`scanned_rows`, `returned_rows`, `estimated_memory_bytes`) and adjust tenant/contract `PolicyLimits` if legitimate traffic is hitting `max_rows` or `max_scanned_rows`.

---

### F. Stale Guarded Mutation Previews & Policy Bypass Denials (`Conflict` / `Forbidden`, `S07`)
**Symptoms:**
- `execute_guarded_mutation` fails with `Conflict: stale preview` (`L19`).
- Direct VartaQL `update`/`delete` or SQL `UPDATE`/`DELETE` fails with `Forbidden: direct mutation on '...' denied` (`L20`).

**Action:**
1. **Stale preview (`L19`):** A concurrent insert/update/delete or catalog/policy change occurred after `preview_guarded_mutation`. No writes were committed. Have the operator generate a fresh preview and obtain a new approval.
2. **Direct mutation denied (`L20`):** The collection is protected by `set_guarded_mutation_required(collection, true)`. Route changes through the `preview` → `approve` → `execute_guarded_mutation` workflow instead of raw SQL/VartaQL.

---

### G. Enterprise Audit Chain & Tenant Quota Incidents (`S05`)
**Symptoms:**
- `ResourceLimit` on tenant concurrency (`TenantQuota::max_concurrent_queries`) or audit verification alert.

**Action:**
1. Run `Engine::verify_audit_chain()` to verify SHA-256 hash-chain continuity across `ChainedAuditLog` entries.
2. Inspect active queries per tenant and adjust `TenantQuota` or `PolicyLimits` via admin APIs if a tenant is legitimately hitting concurrency caps.
3. For key rotation, use `KeyHierarchy::rotate_kek` to re-wrap DEKs online without re-encrypting underlying data segments.

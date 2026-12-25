# ADR-0036 — Security-Preserving Fail-Closed Point-in-Time Recovery (PITR)

- **Status:** Integrated on RC6 security closure branch `p3/wave66-alpha2-rc6-security-closure` (branched from frozen RC5 `9e0d26841849961071562740aaf33c8d57d161a4`; renumbered from `ADR-0033` to avoid collision with PR #33 reserving `0033..0035`; pending Owner review and release-candidate promotion)
- **Date:** 2026-12-25
- **Directive:** Wave 65 Addendum-002 Section 1; Wave 66 Addendum-003 Sections 2 & 3

## Context

Investigation of frozen RC5 (`9e0d268418`) exposed a P0 security defect and multiple fail-open WAL recovery defects in `restore_pitr` / `restore_backup` (`crates/varta-core/src/lib.rs`), `stream_pitr_wal_restore` / `stream_wal_archive` (`crates/varta-storage/src/backup_stream.rs`), and `Session::backup_chunked`:

1. Targeted `restore_pitr(target_seq = Some(seq))` skipped restoring `security_catalog.vdb` and `security_catalog.initialized` whenever `wal_archive.log` existed, allowing immediate `bootstrap_owner` takeover on the restored instance and wiping disabled accounts, rotated passwords, and RBAC grants.
2. Neither full restore nor targeted PITR verified `BackupManifestV2.has_security_catalog` against actual `security_catalog.vdb` presence, permitting silent unauthenticated restore if `security_catalog.vdb` was deleted from the backup.
3. `stream_pitr_wal_restore` silently stopped short when `target_seq` exceeded the archive, silently accepted WAL sequence gaps/duplicates/missing initial segments (producing unbootable databases), and silently ignored truncated/torn trailing frames.
4. Immediately after a checkpoint, `wal_archive.log` is absent (reclaimed WAL), and `restore_pitr(target_seq = Some(older_seq))` silently fell through to restore the full checkpoint `state.seq` instead of failing closed.
5. When post-checkpoint writes existed (`wal_archive.log` starting at `seq > 1`), pre-checkpoint `target_seq` returned `Ok(0)` (empty DB) and post-checkpoint `target_seq` produced an unbootable database.
6. `Session::backup_chunked` silently omitted `security_catalog.vdb` if `backup_key` was `None` (`allow_unencrypted = true`) or if `security_catalog.initialized` existed without `security_catalog.vdb`.

## Decision

1. **Historical Data vs. Backup-Time Security Snapshot Semantics:**
   - Targeted PITR recovers **data** to the exact requested WAL sequence `target_seq`, while restoring the **backup-time `security_catalog.vdb` snapshot** contained in backup `B` (with active bearer tokens excluded).
   - Historical data rollback inside `B` must **never** silently drop `security_catalog.vdb`, roll back security policy to an earlier pre-`B` state, or allow `bootstrap_owner` takeover.
   - **Post-backup security changes:** Because a snapshot backup `B` only contains the security catalog captured when `B` was created, security changes occurring **after** `B` (password rotations, account disables, grant/role revocations, or newly created accounts) are **NOT** present in `B` and are **NOT** silently claimed to be preserved by restoring `B`. When restoring to a historical backup or PITR target, operators **MUST** re-apply and verify all post-backup security deltas before re-exposing the restored instance to traffic. If required security metadata is missing, corrupt, undeclared, or key-mismatched, restore fails closed.
2. **Pre-Staging Security Catalog Validation & Atomic Publish Ordering:**
   - Before creating `target_dir` or writing any files, `restore_pitr` enforces:
     - `manifest.has_security_catalog && !security_catalog.vdb.exists()` → `Corruption`
     - `security_catalog.initialized.exists() && !security_catalog.vdb.exists()` → `Corruption`
     - `is_v2_manifest && !manifest.has_security_catalog && security_catalog.vdb.exists()` → `Corruption`
     - `security_catalog.vdb.exists()` requires both `backup_key` and `target_key` (`Forbidden` otherwise) and must pass `SecurityManager::load_encrypted_catalog` (magic, version, symlink rejection, AEAD tag, JSON schema).
   - `security_catalog.vdb` (mode `0600`, fsync, rename, dir fsync) and `security_catalog.initialized` (fsync, rename, dir fsync) are written **before** `manifest.vdb` is atomically published on both full restores and targeted PITR.
   - `RestoreStagingGuard` removes all staged files (and `target_dir` if created by `restore_pitr`) on any error before manifest publication.
3. **Strict Fail-Closed WAL Archive & Contiguity Rules:**
   - `BackupManifestV2.wal_archive_file` is validated as a single normal filename (no `/`, `\`, `..`, NUL).
   - If a v2 manifest declares `wal_archive_file: Some(name)` and that file is missing, both targeted PITR and full restore fail closed (`Corruption`).
   - `stream_wal_archive` and `stream_pitr_wal_restore` fail closed on `FrameRead::TornTrailingWrite`, clean up `.tmp` files via `TempFileGuard`, and `sync_dir` the parent directory after rename.
   - `stream_pitr_wal_restore` enforces strict contiguous `1, 2, ...` sequence numbers (rejecting missing initial segments, internal gaps, duplicates, and reordering) and fails closed with `NotFound` if `target_seq` is unreachable.
   - When `wal_archive_file` is `None` (e.g., immediately after a checkpoint):
     - `target_seq == Some(state.seq)` restores the verified checkpoint at `state.seq` with its security catalog.
     - Any other `target_seq` fails closed with `NotFound`.
   - `Session::backup_chunked` fails closed before creating `dest` if `security_catalog.initialized` exists without `security_catalog.vdb` (`Corruption`) or if an initialized security catalog would be omitted from an unencrypted backup (`Forbidden`).
4. **Manifest Format Reconciliation (v1 vs. v2):**
   - `DiskJournal::open` enforces strict version invariants: v2 requires `checkpoint_chunked == true && checkpoint_generation >= 1`; v1 requires `checkpoint_chunked == false && checkpoint_generation == 0`.
   - WAL-only PITR (`checkpoint_file: None`) therefore emits canonical v1 `manifest.vdb`; checkpoint restores emit v2 chunked `manifest.vdb` (`VDLI`/`VDLC`).

## Known Limitations / Follow-Up

- **Post-checkpoint historical PITR:** Because `backup()` only archives live `wal.log` (frames strictly after the last checkpoint), arbitrary pre-backup `target_seq` recovery across a checkpoint requires a future continuous base-checkpoint + WAL segment archival pipeline. Until then, `restore_pitr` fails closed instead of silently restoring the wrong point or an unbootable DB.
- **In-memory-only enterprise tenancy/policy maps:** `tenant_by_user`, `roles_by_user`, `collection_tenants`, and `row_policies` in `EngineInner` are not persisted in `security_catalog.vdb` or checkpoints in RC5. RBAC collection-scoped tenant isolation *is* persisted inside `security_catalog.vdb` and preserved by this fix; persisting the remaining policy maps is tracked separately.
- **WAL-seq vs. `CommitSeq` drift on DDL:** `persist_ddl_ops` increments WAL frame `seq` without advancing `txn_mgr` `CommitSeq`, so `concurrent_checkpoint`'s `ckpt_seq` can exceed `tx.snapshot_seq()`. Reconciling these sequence domains is tracked separately.

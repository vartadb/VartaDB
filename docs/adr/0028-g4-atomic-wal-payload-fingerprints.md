# ADR-0028 — Atomic WAL Payload Fingerprints & Fail-Closed Legacy Idempotency (G4 Closure)

- **Status:** Implemented on `p3/wave62-alpha2-rc3-closure` (Draft PR #24, pending Owner review)
- **Wave:** Wave 62 (`VARTADB_PARALLEL_IMPLEMENTATION_WAVE_62_OWNER_REVIEW_GATE`)
- **Related:** `W22-A2-FINDING-01`, Wave 23 (`7bd4161`), Wave 24 (`1a0c764`), Wave 25 (`de5de22`), Wave 61 G4 Audit (`WAVE61_G4_AUDIT.md`)

## Context

Wave 61 ported bounded tenant-scoped `IdempotencyStore`, `idempotency_commit_gate`, SHA-256 canonical write-set fingerprinting, and checkpoint persistence (`CheckpointState::{idempotency_markers, idempotency_fingerprints}`) from Waves 23–25 into the PR #22 lineage (`57219acd38`).

However, two G4 gaps remained:
1. **Un-checkpointed WAL tail:** `StorageOp::IdempotencyMarker` persisted only `(request_id, commit_seq)` without `payload_sha256`. On crash *before* checkpoint, WAL replay restored the marker with `fingerprint = None`, so a subsequent conflicting-payload replay silently returned `Ok(prior_seq)` instead of rejecting with `ErrorCode::Conflict` (`40001`).
2. **Legacy un-fingerprinted records:** Replaying a `request_id` recovered from a legacy WAL frame or legacy checkpoint lacking a stored fingerprint could not verify payload equivalence, yet silently returned `Ok(prior_seq)`.

## Decision

1. **Atomic WAL payload fingerprint:**
   - Extend `StorageOp::IdempotencyMarker` in `varta-storage` with:
     ```rust
     #[serde(default, skip_serializing_if = "Option::is_none")]
     payload_sha256: Option<String>,
     ```
   - Extend `WalRecord` and `Transaction` in `varta-txn` with `payload_sha256: Option<String>` (`Transaction::set_request_payload_sha256`).
   - In `Session::commit_managed_with_request_id`, compute the canonical write-set SHA-256 hex digest via `Transaction::canonical_write_set_bytes()` + `varta_security::sha256_hex` and pass it into `Transaction` so `CoreDurabilityHook::persist_commit` writes the marker and fingerprint **atomically in the same AEAD-encrypted, CRC32-framed WAL entry** as the transaction's mutations.
   - Pass `payload_sha256` through both `CoreDurabilityHook::persist_commit` and `Engine::open` WAL replay into `IdempotencyStore::insert_bounded`.

2. **Backward-compatible recovery:**
   - Legacy WAL entries missing `payload_sha256` and legacy checkpoints missing `idempotency_fingerprints` deserialize cleanly with `None` without crashing or fabricating hashes.
   - `Engine::lookup_request_id` / `lookup_request_id_for_tenant` continue returning `Some(prior_seq)` for legacy entries so recovery/reconciliation tools remain accurate.

3. **Fail-closed legacy replay handling:**
   - When `commit_managed_with_request_id` hits an existing marker with `prior_fp == None`, it MUST **fail closed**: increment `payload_conflicts`, roll back the staged transaction, write zero rows, and return `Err(ErrorCode::Conflict)` (`SQLSTATE 40001`).
   - New entries (`prior_fp == Some(fp)`) return `Ok(prior_seq)` only when `fp == payload_hash`, and otherwise return `Err(ErrorCode::Conflict)` (`40001`) with zero writes.

## Consequences

- **Positive:** Identical conflict-rejection semantics across live memory, un-checkpointed WAL-tail crash recovery, checkpointed recovery, and encrypted backup/restore. Zero risk of silent acceptance of a conflicting retry against a legacy un-fingerprinted marker.
- **Negative / Compatibility:** Clients retrying an idempotent `request_id` that was originally committed on an older binary without fingerprints will receive `40001 Conflict` (fail-closed) rather than silent success. Operators upgrading from legacy un-fingerprinted WAL/checkpoints should drain retries or reconcile via `lookup_request_id` before reusing old keys.
- **Security:** `#[serde(default)]` never fabricates hashes; AEAD + CRC32 authenticate the fingerprint identically to the mutation payload; zero secret leakage.

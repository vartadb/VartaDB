# Wave 6 — Full Owner Architecture Decision Package (Section 12)

**Document ID:** `WAVE6-FULL-OWNER-DECISIONS-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0`  
**Stop Gate:** `VARTADB_PARALLEL_IMPLEMENTATION_WAVE_6_OWNER_REVIEW_GATE`

This document contains the complete, self-contained Owner decision text for `OD-EP03C-01`, `OD-EP03C-02`, `OD-EP03C-03`, `ADR-0025`, and `ADR-0026`, together with the pre-merge qualification status of `EP03-B` PR #5.

---

## 1. Pre-Merge Qualification Status of `EP03-B` PR #5

- **Source Branch & Commit:** `origin/p3/ep03-b-compiler-runtime` @ `fbb4ed66abe4b75c8d74ffac5a48d4e29e8ddd1e` (frozen code SHA `9b6afddde6c40e51740832767eae59cdd44db3a0`).
- **Target Branch:** `phase-3-dev` @ `0e6ab25` (`mergeable: True`, zero merge conflicts).
- **Verified Qualification Evidence:**
  - `22` `varta-script` unit/compiler tests + `11` `ep03_b_resource_audit` regressions: **`PASS`**.
  - `900s` Linux GNU ASan fuzzing: `vscript_pir_decode` (`49831272805`, `51,680,471` runs, `0` crashes) + `vscript_parser` (`49826081078`): **`PASS`**.
  - `15-min` soak (`ep03_b_soak_7933d715.log`): `900.01s`, `37,934,468` exec ops, `0` unexpected errors, `peak_rss_kib = 4,000`: **`PASS`**.
  - PR #5 CI (`49831229628`): `format_clippy`, `ubuntu-latest`, `windows-latest` **`PASS`**; `macos-latest` **`CANCELLED`** (preserved verbatim; covered by native `aarch64-apple-darwin` parity).
- **Wave 5 / Wave 6 Status:** `OD-W5-03` (`EP03-B` PR #5 merge) remained **`NOT_AUTHORIZED`** during Wave 5 so PR #5 remains unmerged awaiting explicit Owner execution of `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE` and merge into `phase-3-dev`.

---

## 2. Decision `OD-EP03C-01`: `FieldType::Date` vs. `FieldType::Timestamp` in `varta-types` / `varta-script`

### 2.1 Problem Statement
`varta-sql` and `varta-catalog` distinguish `DATE` (`FieldType::Date`) and `TIMESTAMP` (`FieldType::Timestamp`), whereas `varta-script` (`EP03-B`) operates over `varta_types::Value`. `EP03-C` (`VS-DB`) must bind `:name` parameters into `sql.query` / `vartaql.query` and project result rows back into VartaScript values without silent calendar/timezone truncation, type-confusion bugs, or breaking `VDBS` v2 on-disk segment compatibility.

### 2.2 Alternatives Considered
1. **Option A — Metadata-Only `FieldType::Date` Mapped to Normalized Midnight-UTC `Timestamp`:**
   - Keep `varta_types::Value` and `VDBS` v2 wire/disk encodings unchanged.
   - Represent `DATE` as `FieldType::Date` in `varta-catalog` metadata, and enforce strict midnight-UTC normalization (`00:00:00.000Z`) at the `CompileBinder` and `ScriptHost` boundary when binding or returning `DATE` values.
2. **Option B — New `Value::Date(i32)` Variant in `varta-types` & `VDBS`:**
   - Introduce a new `Value::Date(i32)` (days since epoch) variant across `varta-types`, `varta-storage` (`VDBS` format), `varta-ir`, `varta-query`, `varta-sql`, and `varta-script` PIR.

### 2.3 Recommended Design (Option A)
Adopt **Option A**: retain `varta_types::Value` without adding a new `Value::Date` variant in `EP03-C`, and enforce `FieldType::Date` semantics via `CompileBinder` metadata validation and midnight-UTC normalization.

### 2.4 Evaluation Criteria
- **Security:** Eliminates new enum-discriminant deserialization surfaces in `VDBS` v2, WAL recovery, and PIR decoders (`#![forbid(unsafe_code)]`), and prevents implicit local-timezone-offset spoofing in `RowFieldPolicy` and `VQL11` temporal predicates.
- **Performance:** Zero extra enum discriminant size or PIR/WAL re-encoding overhead; preserves existing `varta-storage` segment compression and index key ordering.
- **Compatibility:** 100% backward-compatible with `v0.2.0-alpha.1` `VDBS` v2 segments, `varta-sql` (S1/S2), and `varta-vql` (v0.4).
- **Reversibility:** High. `FieldType::Date` already isolates the calendar contract in `varta-catalog` and `CompileBinder`; a dedicated `Value::Date` variant can be introduced in a future `VDBS` v3 migration if sub-day/era range requirements demand it.
- **Long-Term Maintenance:** Maintains a single canonical temporal representation inside the `varta-script` VM, avoiding duplicate date/time arithmetic opcodes in PIR.
- **Acceptance Criteria:**
  1. `CompileBinder` rejects non-midnight or malformed date bindings fail-closed (`ErrorCode::InvalidQuery` / `TypeMismatch`).
  2. `100%` round-trip parity verified in `varta-sql` + `varta-script` `VS-DB` tests for `DATE` and `TIMESTAMP` columns.
  3. Zero `VDBS` v2 on-disk format changes.

---

## 3. Decision `OD-EP03C-02`: `VST-X09` Standalone `WRITE` Idempotency Scope for `EP03-D`

### 3.1 Problem Statement
`EP03-C` (`VST-X01..X10`) executes `READ` routines inside caller transactions and defines the `WRITE` contract (`sql.exec` / `vartaql.exec`), while full `WRITE` execution is staged for `EP03-D`. When a standalone `WRITE` routine is invoked outside an explicit `BEGIN ... COMMIT` block and encounters a post-commit transport ambiguity (`UnknownCommit`) or SSI serialization conflict (`40001`), retry behavior must be unambiguous so VartaDB never causes duplicate mutations or breaks `ChainedAuditLog` (`ADR-0016`) traceability.

### 3.2 Alternatives Considered
1. **Option A — Explicit Caller-Supplied `client_req_id` / `idempotency_key` Required for Safe Retry (No Silent VM Auto-Retry):**
   - Standalone `WRITE` routines never auto-retry inside the VM or `ScriptHost`.
   - Callers requiring idempotent replay on `UnknownCommit` must supply an explicit `client_req_id` bound to the transaction deduplication record (`RR-M16A-ADV-02`).
2. **Option B — Implicit Automatic VM Replay on `UnknownCommit` / `40001`:**
   - The `varta-script` runtime automatically re-executes the `WRITE` routine on transient `UnknownCommit` or `40001` errors.

### 3.3 Recommended Design (Option A)
Adopt **Option A**: zero hidden VM auto-retries for standalone `WRITE` routines; require explicit caller-supplied `client_req_id` for idempotent replay.

### 3.4 Evaluation Criteria
- **Security:** Prevents double-spending and duplicate ledger mutations on `UnknownCommit`, and preserves 1:1 correlation in `ChainedAuditLog` (`ADR-0016`) between caller request and committed side effect.
- **Performance:** Avoids speculative write-set buffering and retry amplification storms under `40001` SSI contention.
- **Compatibility:** Aligns directly with `M16-A` / `M16-B` `client_req_id` deduplication (`RR-M16A-ADV-02`) and `varta-server` HTTP/JSON `UnknownCommit` error contracts.
- **Reversibility:** High. `EP03-D` or caller SDKs can add opt-in idempotency wrappers/annotations later without breaking non-idempotent callers.
- **Long-Term Maintenance:** Keeps the `varta-script` VM deterministic and stateless across retries, avoiding hidden retry state machines inside `varta-core`.
- **Acceptance Criteria:**
  1. `VST-X09` negative test confirms standalone `WRITE` surfaces `UnknownCommit` / `40001` fail-closed without silent VM retry.
  2. `VST-X09` positive test confirms duplicate `client_req_id` returns the cached commit outcome without re-executing the `WRITE` routine.

---

## 4. Decision `OD-EP03C-03`: `TD03` (`VST-X10` VartaUndo) Gate & `EP04`/`EP05`/`EP06`/`VartaCache` Exclusion from `EP03-C`

### 4.1 Problem Statement
`EP03-C` (`VS-DB`) integrates VartaScript with `varta-txn`, `varta-ir`, and `varta-security`. Exposing `UNDO` (`TD03`), event triggers (`EP04`), materialized views/schedules (`EP05`/`EP06`), or `VartaCache` mutations inside `EP03-C` would expand the security and recovery blast radius before `EP03-C` transaction and RBAC boundaries are proven.

### 4.2 Alternatives Considered
1. **Option A — Strict Exclusion & Fail-Closed Gate:**
   - Explicitly exclude `TD03` (`VST-X10` `UNDO`), `EP04`, `EP05`, `EP06`, and `VartaCache` from `EP03-C`.
   - Reject `UNDO`, `RULE`, `BRANCH`, and DDL statements inside `CompileBinder` with `ErrorCode::UnsupportedFeature`.
2. **Option B — Partial `UNDO` / Cache Access in `EP03-C`:**
   - Expose `VartaUndo` and `VartaCache` host functions in `EP03-C` V1.

### 4.3 Recommended Design (Option A)
Adopt **Option A**: enforce strict exclusion of `TD03` (`VST-X10`), `EP04`, `EP05`, `EP06`, and `VartaCache` from `EP03-C` at `CompileBinder` and `ScriptHost`.

### 4.4 Evaluation Criteria
- **Security:** Enforces least-privilege `SECURITY INVOKER` execution, prevents un-audited cache/trigger side-channel mutations, and guarantees WAL recovery never re-executes VartaScript.
- **Performance:** Keeps `EP03-C` `ScriptHost::execute_bound` overhead minimal and predictable within the `1,000,000` fuel and `5s` deadline budgets.
- **Compatibility:** Preserves `ADR-0022` acyclic crate boundaries (`varta-script` depends exclusively on `varta-types`) and `phase-3-dev` `TD03` stability.
- **Reversibility:** High. Subsequent milestones (`EP03-D`, `EP04`) can incrementally enable gated host traits after dedicated threat modeling.
- **Long-Term Maintenance:** Prevents premature coupling between `varta-script` and `varta-cache-proto`, trigger dispatchers, or undo subsystems.
- **Acceptance Criteria:**
  1. `CompileBinder` fail-closed tests reject `UNDO`, `RULE`, `BRANCH`, and DDL inside `sql.query` / `sql.exec` / `vartaql.query` / `vartaql.exec`.
  2. `varta-script/Cargo.toml` depends exclusively on `varta-types` (verified by `validate_governance.py --ci`).

---

## 5. `ADR-0025`: `M16-B` Multi-Raft Sharded Consensus & Metadata Group `0`

### 5.1 Problem Statement
`M16-A` (`0ae07a9e46` / `acc8c6a3ce`) qualifies single-group `raft-rs` consensus. Horizontal scaling across shards/ranges requires Multi-Raft (`M16-B`) with a deterministic shard-group scheduler, authoritative cluster metadata, bounded memory/disk/network budgets, and mutual TLS transport — without introducing lock contention across async `.await` boundaries or violating `#![forbid(unsafe_code)]`.

### 5.2 Alternatives Considered
1. **Option A — Sharded Single-Owner `RawNode` Actor Pool (`group_id % N_sched`) + Authoritative Metadata Group `0` over `raft-rs`:**
   - Sole consensus backend: `raft-rs` (`vartadb/raft-rs@b0ab5ee`); OpenRaft remains `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`.
   - Each `RawNode` is owned exclusively by one scheduler shard (`group_id % N_sched`), eliminating `Arc<Mutex<RawNode>>`.
   - WAL `fsync` runs via `tokio::task::spawn_blocking` before `RawNode::advance()`, with coalesced `100ms` ticks and quiescent group hibernation.
   - Group `0` holds authoritative shard-placement metadata and `(group_id, final_epoch)` tombstones.
   - Multiplexed mTLS 1.3 transport (`WebPkiClientVerifier`).
   - Cross-group transactions fail closed (`ErrorCode::UnsupportedFeature`) until `M16-C` (2PC/percolator over Multi-Raft).
   - Carries forward all `M16-A` adversarial remedies: `RR-M16A-ADV-01` (jittered WAL compaction after snapshot `fsync` + durable `applied_index`), `RR-M16A-ADV-02` (bounded `applied_ops` / dedup ring buffer returning `ResourceLimit` on overflow), and `RR-M16A-ADV-03` (per-peer in-flight message/byte caps + `OutboundTransportBudget`).
2. **Option B — One Tokio Task + `Arc<Mutex<RawNode>>` per Raft Group:**
   - Spawns an independent Tokio task and shared mutex per group without shard coalescing.

### 5.3 Recommended Design (Option A)
Adopt **Option A**: sharded single-owner `RawNode` actor pool over `raft-rs` with Group `0` authoritative metadata and `M16-A` adversarial remedies carried forward.

### 5.4 Evaluation Criteria
- **Security:** Multiplexed mTLS 1.3 (`WebPkiClientVerifier`) prevents unauthorized peer join/vote injection; `#![forbid(unsafe_code)]` preserved; `RR-M16A-ADV-02` / `ADV-03` prevent memory/transport exhaustion DoS.
- **Performance:** Zero `Arc<Mutex<RawNode>>` contention; coalesced `100ms` ticks and quiescent hibernation bound idle CPU; `spawn_blocking` prevents blocking Tokio reactor threads on `fsync`.
- **Compatibility:** Direct evolution of `M16-A` `raft-rs` storage/transport traits; cross-group transactions fail closed cleanly until `M16-C`.
- **Reversibility:** Medium (core Multi-Raft topology decision; Group `0` schema versioned for forward migration).
- **Long-Term Maintenance:** Single `raft-rs` backend across `M16-A`, `M16-B`, and `M16-C`; uniform `MRFT-01..14` test suite.
- **Acceptance Criteria:**
  1. `M16-A` Stop Gate 1 closed (`Independent Human Reviewer` assigned and signed off).
  2. `MRFT-01..14` executable test-first suite (`NOT_RUN` at Wave 6) passes 100%, including Group `0` tombstone fencing, `spawn_blocking` `fsync` durability, `RR-M16A-ADV-01..03` bounds, and fail-closed cross-group transaction rejection.

---

## 6. `ADR-0026`: Enterprise Shared Foundation & Non-Destructive `VartaLicense`

### 6.1 Problem Statement
Enterprise capabilities (`VartaLifecycle`, `VartaShield`, `VartaVault`, `VartaSentinel`, `VartaKey`, and Sovereign Enterprise `SecurityDomain` MAC + air-gap) require a shared licensing, entitlement, and control-plane foundation. Poorly designed licensing can introduce destructive lockouts, phone-home telemetry risks, or cyclic dependencies into core storage/transaction crates.

### 6.2 Alternatives Considered
1. **Option A — Acyclic Control-Plane Entitlements + Offline Ed25519 Non-Destructive `VartaLicense`:**
   - Strict acyclic crate hierarchy: `varta-types` -> `varta-security` -> `varta-core` -> `varta-server` / `varta-cli`. `varta-storage` and `varta-txn` **never** import `VartaLicense`.
   - Offline Ed25519-signed license manifest with **zero phone-home** (`Apache-2.0` core preserved).
   - **Strict Non-Destructive Invariant (`ENT-01`, `ENT-10`):** License expiration or tamper **NEVER** deletes data, disables AEAD encryption, or blocks reads, exports, backups, or PITR. Only new enterprise control-plane expansions fail closed (`ErrorCode::LicenseExpired` / `EntitlementRequired`).
   - Consolidated enterprise services: `VartaLifecycle`, `VartaShield`, `VartaVault`, `VartaSentinel`, `VartaKey`, and Sovereign Enterprise (`SecurityDomain` MAC + air-gap).
2. **Option B — Online License Server / Hard-Stop Engine Lockout:**
   - Periodic network license checks and read/write lockout on expiration.

### 6.3 Recommended Design (Option A)
Adopt **Option A**: acyclic control-plane-only `VartaLicense` with offline Ed25519 verification, zero phone-home, and strict non-destructive expiration guarantees.

### 6.4 Evaluation Criteria
- **Security:** Zero network phone-home eliminates exfiltration/SSRF vectors and enables air-gapped Sovereign Enterprise deployments; AEAD and `ChainedAuditLog` remain unconditionally active even if a license expires.
- **Performance:** License signature verification occurs at startup/reload in `varta-core` control plane with zero per-query or per-transaction hot-path overhead in `varta-storage` / `varta-txn`.
- **Compatibility:** Preserves `Apache-2.0` core engine availability (`v0.2.0-alpha.1` / `0.2.0-dev`) and guarantees full customer data/backup/PITR egress at all times.
- **Reversibility:** High — crate boundary isolation allows enterprise modules to be enabled/disabled cleanly without touching `VDBS` v2 or `varta-txn`.
- **Long-Term Maintenance:** Single `VartaLicense` verifier in `varta-security` shared across `VartaLifecycle`, `VartaShield`, `VartaVault`, `VartaSentinel`, and `VartaKey`.
- **Acceptance Criteria:**
  1. `validate_governance.py --ci` confirms `varta-storage` and `varta-txn` have zero dependency on `VartaLicense`.
  2. `ENT-01..10` executable test suite (`NOT_RUN` at Wave 6) passes 100%, verifying that expired/tampered manifests fail closed on new enterprise expansions while reads, AEAD, exports, backups, and PITR remain 100% operational.

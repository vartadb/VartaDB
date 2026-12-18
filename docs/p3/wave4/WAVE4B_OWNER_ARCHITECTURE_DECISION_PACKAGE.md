# Wave 4B Owner Architecture Decision Package (Stream D & G)

**Document ID:** `WAVE4B-OWNER-DECISIONS-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | **License:** `Apache-2.0`  
**Gate Stop:** `VARTADB_PARALLEL_IMPLEMENTATION_WAVE_4B_OWNER_REVIEW_GATE`

---

## 1. Pre-Merge Qualification of `EP03-B` PR #5 (Stream D)

- **Branch & Target:** `p3/ep03-b-compiler-runtime` @ `fbb4ed66abe4b75c8d74ffac5a48d4e29e8ddd1e` (frozen code SHA `9b6afddde6c40e51740832767eae59cdd44db3a0`) -> `phase-3-dev` @ `0e6ab25` (`mergeable: True`).
- **Verified Qualification Evidence:**
  - `22` `varta-script` tests + `11` `ep03_b_resource_audit` regressions: **`PASS`**.
  - `900s` Linux GNU ASan fuzzing: `vscript_pir_decode` (`49831272805`, `51,680,471` runs, `0` crashes) + `vscript_parser` (`49826081078`): **`PASS`**.
  - `15-min` soak (`ep03_b_soak_7933d715.log`): `900.01s`, `37,934,468` exec ops, `0` unexpected errors, `peak_rss_kib = 4,000`: **`PASS`**.
  - PR #5 CI (`49831229628`): `format_clippy`, `ubuntu-latest`, `windows-latest` **`PASS`**; `macos-latest` **`CANCELLED`** (preserved verbatim; covered by native `aarch64-apple-darwin` parity).
- **Owner Action:** Accept `VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE` and merge PR #5 into `phase-3-dev`.

---

## 2. Pending `EP03-C` (`VS-DB`) Owner Architecture Decisions

All three decisions below are required to clear `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE` (Stop Gate 2).

### Decision `OD-EP03C-01`: `FieldType::Date` vs. `FieldType::Timestamp` in `varta-types` / `varta-script`

1. **Exact Decision ID:** `OD-EP03C-01`
2. **Problem Statement:** `varta-sql` and `varta-catalog` support `DATE` and `TIMESTAMP` semantics, whereas `varta-script` (`EP03-B`) operates over `varta_types::Value`. `EP03-C` (`VS-DB`) must bind `:name` parameters and return row fields without silent calendar/timezone truncation or breaking `VDBS` v2 on-disk compatibility.
3. **Architecture Alternatives:**
   - *Option A (Metadata-Only Alias over `Value::Timestamp` / `i64` epoch ms):* Keep `varta_types::Value` unchanged; represent `DATE` as `FieldType::Date` catalog metadata mapped to midnight-UTC `Timestamp` in `VS-DB`.
   - *Option B (New `Value::Date(i32)` Variant in `varta-types` & `VDBS`):* Add a distinct `Value::Date` variant across `varta-types`, `varta-storage`, `varta-ir`, and `varta-script` PIR.
4. **Recommended Alternative:** **Option A** (Metadata-only `FieldType::Date` mapped to normalized midnight-UTC `Timestamp` in `EP03-C`, with strict calendar validation at the `CompileBinder` boundary).
5. **Security:** Eliminates type-confusion deserialization vectors in `VDBS` v2 / WAL / PIR decoders (`#![forbid(unsafe_code)]`) and prevents implicit timezone-offset spoofing in `RowFieldPolicy` / `VQL11` predicates.
6. **Performance:** Zero extra enum discriminant overhead or PIR/WAL re-encoding cost; preserves existing `varta-storage` segment encoding.
7. **Compatibility:** 100% backward-compatible with `v0.2.0-alpha.1` `VDBS` v2 segments, `varta-sql`, and `varta-vql`.
8. **Reversibility:** High — `FieldType::Date` metadata already isolates the calendar contract; a dedicated `Value::Date` variant can be introduced in a future `VDBS` v3 migration if needed.
9. **Long-Term Maintenance:** Single `Timestamp` canonical representation in `varta-script` runtime avoids duplicating date/time arithmetic opcodes in PIR.
10. **Acceptance Criteria:** `CompileBinder` rejects non-midnight/malformed date bindings fail-closed (`InvalidQuery`/`TypeMismatch`), `100%` round-trip parity in `varta-sql` + `varta-script` `VS-DB` tests, and zero `VDBS` v2 format changes.

---

### Decision `OD-EP03C-02`: `VST-X09` Standalone `WRITE` Idempotency Scope for `EP03-D`

1. **Exact Decision ID:** `OD-EP03C-02`
2. **Problem Statement:** `EP03-C` (`VST-X01..X10`) executes `READ` routines inside caller transactions and defines the `WRITE` contract (`sql.exec`/`vartaql.exec`), while full `WRITE` execution is staged for `EP03-D`. When a standalone `WRITE` routine is invoked outside an explicit `BEGIN ... COMMIT` block and encounters a post-commit transport ambiguity (`UnknownCommit`), retry safety must be defined without violating `VartaDB` durability or `40001` SSI semantics.
3. **Architecture Alternatives:**
   - *Option A (Explicit Caller-Supplied `idempotency_key` / `client_req_id` Required for Safe Retry):* Standalone `WRITE` routines do not auto-retry by default; callers requiring idempotent replay must pass an explicit `client_req_id` bound to the transaction dedup record (`RR-M16A-ADV-02`).
   - *Option B (Implicit Automatic VM Replay on `UnknownCommit` / `40001`):* Runtime automatically re-executes the `WRITE` routine on transient failure.
4. **Recommended Alternative:** **Option A** (Explicit caller-supplied `client_req_id` for idempotent standalone `WRITE`; zero hidden VM auto-retries).
5. **Security:** Prevents double-spending / duplicate ledger mutations on `UnknownCommit` and preserves `ChainedAuditLog` (`ADR-0016`) 1:1 correlation between caller request and committed side effect.
6. **Performance:** Avoids speculative write-set buffering or hidden retry amplification under contention (`40001` SSI).
7. **Compatibility:** Aligns directly with `M16-A` / `M16-B` `client_req_id` dedup (`RR-M16A-ADV-02`) and `varta-server` HTTP/JSON `UnknownCommit` semantics.
8. **Reversibility:** High — `EP03-D` can add opt-in idempotency headers/annotations later without breaking non-idempotent callers.
9. **Long-Term Maintenance:** Keeps `varta-script` VM deterministic and stateless across retries, avoiding hidden retry state machines inside `varta-core`.
10. **Acceptance Criteria:** `VST-X09` negative test confirms standalone `WRITE` surfaces `UnknownCommit` / `40001` without silent retry; positive test confirms duplicate `client_req_id` returns cached outcome without re-executing `WRITE`.

---

### Decision `OD-EP03C-03`: `TD03` (`VST-X10` VartaUndo) Gate & `EP04`/`EP05`/`EP06`/`VartaCache` Exclusion from `EP03-C`

1. **Exact Decision ID:** `OD-EP03C-03`
2. **Problem Statement:** `EP03-C` (`VS-DB`) integrates VartaScript with `varta-txn`, `varta-ir`, and `varta-security`. Allowing `UNDO` (`TD03`), triggers (`EP04`), views/schedules (`EP05`/`EP06`), or `VartaCache` mutations inside `EP03-C` would expand the blast radius before `EP03-C` transaction/RBAC boundaries are proven.
3. **Architecture Alternatives:**
   - *Option A (Strict Exclusion & Fail-Closed Gate):* Keep `TD03` (`VST-X10` `UNDO`), `EP04`, `EP05`, `EP06`, and `VartaCache` explicitly excluded from `EP03-C`; reject `UNDO` / `RULE` / `BRANCH` statements in `CompileBinder` (`UnsupportedFeature`).
   - *Option B (Partial `UNDO` / Cache Access in `EP03-C`):* Expose `VartaUndo` and `VartaCache` host functions in `EP03-C` V1.
4. **Recommended Alternative:** **Option A** (Strict exclusion; `TD03` (`VST-X10`) and `EP04`/`EP05`/`EP06`/`VartaCache` remain gated out of `EP03-C`).
5. **Security:** Enforces least-privilege `SECURITY INVOKER` surface, prevents un-audited side-channel mutations, and ensures WAL recovery never re-executes VartaScript.
6. **Performance:** Keeps `EP03-C` `ScriptHost::execute_bound` overhead minimal and predictable within the `1,000,000` fuel / `5s` deadline budgets.
7. **Compatibility:** Preserves `ADR-0022` acyclic crate boundaries (`varta-script` -> `varta-types` only) and `phase-3-dev` `TD03` stability.
8. **Reversibility:** High — future milestones (`EP03-D` / `EP04`) can incrementally enable gated host traits after dedicated threat modeling.
9. **Long-Term Maintenance:** Prevents premature coupling between `varta-script` and `varta-cache-proto` or trigger/undo subsystems.
10. **Acceptance Criteria:** `CompileBinder` fail-closed tests reject `UNDO`, `RULE`, `BRANCH`, and DDL inside `sql.query`/`sql.exec`/`vartaql.query`/`vartaql.exec`; `varta-script` `Cargo.toml` depends exclusively on `varta-types`.

---

## 3. `ADR-0025` (`M16-B` Multi-Raft) & `ADR-0026` (Enterprise) Owner Review (Stream G)

### A. `ADR-0025` — `M16-B` Multi-Raft Sharded Consensus & Metadata Group `0`
- **Sole Consensus Backend:** `raft-rs` (`vartadb/raft-rs@b0ab5ee`); OpenRaft remains `SUPERSEDED_BY_OWNER_ARCHITECTURE_DECISION`.
- **Architecture:** Sharded single-owner `RawNode` actor pool (`group_id % N_sched`, zero `Arc<Mutex<RawNode>>`), `spawn_blocking` `fsync` before `advance()`, coalesced `100ms` tick + quiescent hibernation, Group `0` authoritative metadata + `(group_id, final_epoch)` tombstones, multiplexed mTLS 1.3 transport (`WebPkiClientVerifier`), and cross-group txns fail-closed (`UnsupportedFeature`) until `M16-C`.
- **Carries Forward `M16-A` Adversarial Remedies:**
  - `RR-M16A-ADV-01`: Jittered WAL disk compaction after `snapshot` `fsync` + durable `applied_index`.
  - `RR-M16A-ADV-02`: Bounded `applied_ops` / dedup ring buffer (`ResourceLimit` on overflow).
  - `RR-M16A-ADV-03`: Per-peer in-flight message/byte caps + `OutboundTransportBudget`.
- **Executable Test-First Suite:** `MRFT-01..14` (`NOT_RUN`, gated on **Stop Gate 1** `M16-A` closure and **Stop Gate 4** `ADR-0025` approval).

### B. `ADR-0026` — Enterprise Shared Foundation & Non-Destructive `VartaLicense`
- **Acyclic Hierarchy:** `varta-types` -> `varta-security` -> `varta-core` -> `varta-server` / `varta-cli`. `varta-storage` and `varta-txn` never import `VartaLicense`.
- **Strict Non-Destructive `VartaLicense` (`ENT-01`, `ENT-10`):** Offline Ed25519-signed manifest, **zero phone-home**. Expiration or tamper **NEVER** deletes data, disables AEAD, or blocks reads, exports, backups, or PITR. Only new enterprise control-plane expansions fail closed (`LicenseExpired` / `EntitlementRequired`).
- **Consolidated Services:** `VartaLifecycle`, `VartaShield`, `VartaVault`, `VartaSentinel`, `VartaKey`, and Sovereign Enterprise (`SecurityDomain` MAC + air-gap).
- **Executable Test-First Suite:** `ENT-01..10` (`NOT_RUN`, gated on **Stop Gate 4** `VARTADB_ENTERPRISE_EXPANSION_ARCHITECTURE_REVIEW_GATE`).

# VartaDB Architecture Owner Decision Package

**Document ID:** `WAVE4-OWNER-DECISIONS-001`  
**Date:** `2026-12-18`  
**Branch:** `p3/wave4-docs` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Explicit Owner Decisions Required

| Decision ID | Subject | Current State | Options / Recommended Action |
|---|---|---|---|
| **DEC-01 (`M16-A`)** | `M16-A` Closure & macOS Equivalence | `0ae07a9e46` (`41/41` tests, `9/9` ASan fuzz `50176984119`, `3600s` soak); `Independent Human Reviewer = PENDING`; hosted `macos-latest` = `CANCELLED` | 1. Assign `Independent Human Reviewer`.<br>2. Approve native `aarch64-apple-darwin` equivalence (preserving `CANCELLED` in CI records).<br>3. Sign off `M16-A` closure. |
| **DEC-02 (`EP03-B`)** | PR #5 Merge (`VARTASCRIPT_EP03_B_OWNER_ACCEPTANCE_GATE`) | Frozen at `origin/p3/ep03-b-compiler-runtime` @ `fbb4ed6` (`22` + `11` tests PASS, `900s` ASan PASS) | Merge PR #5 into `phase-3-dev`. |
| **DEC-03 (`EP03-C`)** | `VARTASCRIPT_EP03_C_ARCHITECTURE_APPROVAL_GATE` | Stopped at gate | Decide: (a) `FieldType::Date` vs `Timestamp`, (b) `VST-X09` standalone `WRITE` idempotency scope for `EP03-D`, (c) confirm `TD03` (`VST-X10`) gate. |
| **DEC-04 (`SQLC01`)** | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` | `BLOCKED` | Resolve ISO/IEC 9075 normative access or issue formal owner waiver before `EP02`/`SQLC08` coding. |
| **DEC-05 (`M16-B`)** | `ADR-0025` Multi-Raft Architecture | `DESIGN_AND_TEST_SPEC_COMPLETE` (`MRFT-01..14`, `RR-M16A-ADV-01..03`) | Approve `ADR-0025` (sharded `RawNode`, Group `0` tombstones, `raft-rs` sole backend) gated on `DEC-01`. |
| **DEC-06 (`ENT`)** | `ADR-0026` Enterprise Shared Foundation | Stopped at `VARTADB_ENTERPRISE_EXPANSION_ARCHITECTURE_REVIEW_GATE` | Approve `ADR-0026` (`ENT-01..10`, `Apache-2.0` core preserved, offline Ed25519 non-destructive licensing). |
| **DEC-07 (`CI / Pilots`)** | Remote CI Budget & Pilot Repo Access | Zero paid infra provisioned; `pi3` & `beeb.ly` repos not accessed | Approve ephemeral Remote CI budget (`wave4-real-client-qual.yml`) and explicit pilot repo access if proceeding. |

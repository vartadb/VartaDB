# VartaDB Phase 2.6 — Developer-Alpha Release Preparation (DRAFT — NOT EXECUTED)

**Status:** `PREPARED_ONLY` — **No merge to `main`, release tag, package publication, or Phase 3 start is authorized without separate explicit owner approval.**

---

## 1. Proposed Phase 2.6 Developer-Alpha Release Notes
- **Release Scope:** Phase 2.6 Developer-Alpha (`VartaQL v0.4`, scoped SQL S1/S2 & SQL:2023 alignment, Unified `vartadb` CLI, `VARF` continuous verification framework, MVCC `gc_versions()`, ADR-0015 commit-time referential integrity, Durable Bounded `ChainedAuditLog` [ADR-0016], Bounded Durable `CdcStore` [ADR-0017]).
- **Explicit Disclaimers:** Developer-alpha pre-release only. **Not** enterprise production-ready, **not** full ISO/IEC 9075:2023 Core SQL conformant (`SQLC01` remains `UNRESOLVED_NORMATIVE_ACCESS`), and **not** financial-grade (`FMC01–FMC10` deferred to Phase 3+).

## 2. Versioning Recommendation
- **Recommended Tag:** `v0.2.0-alpha.1` (superseding Phase 2.5 `v0.1.0-alpha`, reflecting `VartaQL v0.4` + SQL S2 closure + Unified CLI + durable Audit/CDC additions while remaining pre-1.0 alpha).

## 3. Repository Compatibility Matrix

| Repository | Branch | Frozen Candidate SHA | Notes |
| --- | --- | --- | --- |
| `VartaDB` | `phase-2.6-validation` | `2c2e27b88bdc4c2cce1e0f3df0847d626c8ab5d2` (code `285088c`) | Engine, CLI, Server, VARF, ADRs |
| `VartaDB-Connector` | `phase-2.6-validation` | `d6948db58cf7d1607230ebad9708588d50bed5f7` | Rust, Python, TS (Node 20 TLS), Go, Java, PHP |
| `VartaDB-Studio` | `phase-2.6-validation` | `992fc7afc1f47d1b71c2dafa55a8049c128e1372` | `DEFECT-STUDIO-001` & `002` resolved |

## 4. Production Merge Plan (Pending Owner & Human Reviewer Sign-Off)
1. Obtain Independent Human Reviewer sign-off in [T11_INDEPENDENT_REVIEW_PACKAGE.md](file:///Users/daniel/DEV/VARTADB/docs/T11_INDEPENDENT_REVIEW_PACKAGE.md).
2. Obtain explicit owner release authorization.
3. Fast-forward / merge `phase-2.6-validation` into `main` via reviewed PR in `VartaDB`, `VartaDB-Connector`, and `VartaDB-Studio` (preserving CI workflows and branch protection).
4. Re-verify `VartaDB CI` on `main` post-merge before tagging `v0.2.0-alpha.1`.

## 5. Migration, Storage Compatibility & Rollback Plan
- **Storage & Migration:** Existing Phase 2.5 WAL/VDBS data directories remain compatible. Enabling `AuditDurabilityMode::DurableSegments` / `CdcDurabilityMode::DurableSegments` creates `audit_<seq>.seg`, `cdc_<seq>.seg`, and `offsets.json` (AEAD encrypted when `encryption_key` is configured; matching key required on reopen).
- **Rollback Plan:** If a regression is discovered post-merge, revert the merge commit on `main` (never force-push), yank/unpublish any alpha tag/artifact if distributed, and retain `v0.1.0-alpha` as fallback.

## 6. Binary, Package & Documentation Publication Checklists (Not Executed)
- **Binaries & Packages:** `[ ]` Tag `v0.2.0-alpha.1` | `[ ]` Build release `vartadb` binaries (Linux/macOS/Windows) with SHA-256 checksums | `[ ]` Publish Connector packages (if separately authorized) | `[ ]` Publish Studio release (if separately authorized).
- **Documentation:** `[ ]` Publish release notes with explicit alpha/SQLC01 disclaimers | `[ ]` Publish ADR-0016 & ADR-0017 | `[ ]` Archive Phase 2.6 VARF manifests & qualification report.

## 7. Phase 3 Handover Register
- Complete `SQLC01` (normative ISO/IEC 9075:2023 access & `SQLC08` Core conformance).
- Add dedicated libFuzzer targets for `audit_<seq>.seg`, `cdc_<seq>.seg`, and `offsets.json` decoders (`KL-03`).
- Pursue `48,000 ops/sec` Memory YCSB-B optimization target (`KL-02`).
- Begin `P3A`/`P3B`/`P3C` (`M14–M17`) only after explicit Phase 2.6 sign-off and Phase 3 owner authorization.

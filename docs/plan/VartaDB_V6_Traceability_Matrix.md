# VartaDB PRD V6 End-to-End Traceability Matrix

**Version:** 1.0 (PRD V6 Companion) | **Date:** 2026-12-13 | **Status:** `DRAFT FOR OWNER REVIEW`  
**Note:** Preserves all existing IDs verbatim. Status reflects actual verified `HEAD` + local `VQL01–VQL15` state (`2026-12-13`); new PRD V6 `SQLC`, `CLI`, and `VARF` (`T00–13`, `VF-028..032`) tasks are **`PLANNED`** until owner approves implementation.

---

## 1. Phase 2.5 (`S01–S12`), Phase 2.6 (`VQL01–VQL15`) & Core Milestones (`M0–M13`)

| Req / Gate ID | Phase | Implementation Crates / Docs | Profile | Mapped `VF` / Test IDs | Current Status (`2026-12-13`) |
|---|---|---|---|---|---|
| `S01` (`M0`) | `P2.5` | `.github/workflows/ci.yml`, workspace | All | `VF-001`, `VF-021`, `T02` | `VERIFIED` (local `fmt`/`clippy` PASS; remote CI `48473615185` on `99687d8b`, re-run pending push) |
| `S02` | `P2.5` | `TEST_MATRIX.md`, `THREAT_MODEL.md` | All | `T00` | `VERIFIED` |
| `S03` (`SQL-01..07`, `M4b`) | `P2.5` | `varta-sql`, `varta-ir`, `varta-core` | Mem/Disk | `VF-005`, `VF-006`, `L14`, `s03_sql_conformance` | `VERIFIED` (`4/4` + `3/3` PASS) |
| `S04` (`M4a`) | `P2.5` | `varta-vql`, `varta-ir`, `varta-query` | Mem/Disk | `VF-004`, `VF-007`, `VF-008`, `L01–17`, `L21–24` | `VERIFIED` (`16/16` + `3/3` + `21/21` PASS) |
| `S05` (`M5`, `M12`, `SEC-01..12`) | `P2.5` | `varta-security`, `varta-server`, `varta-core` | TLS/Disk | `VF-014`, `VF-015`, `s05_enterprise_security_e2e` | `VERIFIED` (local `cargo-deny`/`audit` `NOT RUN`) |
| `S06` | `P2.5` | `varta-core/src/contracts.rs`, `ADR-0009` | Mem/Disk | `VF-017`, `VF-018`, `L18`, `L21`, `s06_query_contracts` | `VERIFIED` (`4/4` PASS) |
| `S07` | `P2.5` | `varta-core/src/guarded_mutations.rs`, `ADR-0010` | Mem/Disk | `VF-016`, `L19`, `L20a–d`, `s07_guarded_mutations` | `VERIFIED` (`3/3` PASS) |
| `S08` (`M8`, `M13`) | `P2.5` | `p2_scale_bench.rs`, `s08_raw_results.log` | Disk/Hybrid | `VF-022`, `VF-023`, `T08` | `VERIFIED` (`2026-12-10` 1M/60m soak + `VQL12` smoke) |
| `S09` (`M3`, `M6`, `M11`) | `P2.5` | `varta-storage`, `varta-txn`, `varta-core` | Disk | `VF-011`, `VF-012`, `VF-013`, `VF-020`, `s09` | `VERIFIED` (`s09` 2/2 + `vql14` 1/1 PASS) |
| `S10` (`M13`) | `P2.5` | `varta-client`, `varta-cli`, `VartaDB-Connector` | TLS | `VF-019`, `s10_sdk_cli_interop` | `VERIFIED` (`s10` 2/2, `varta-cli` 2/2; Studio `NOT VERIFIED`) |
| `S11–S12` (`M7`) | `P2.5` | `STATUS.md`, `validation_manifest.json`, `v0.1.0-alpha` | All | `T11`, `v0.1.0-alpha` (`ef3babf`) | `VERIFIED` |
| `VQL01–02` (`LS01–18`) | `P2.6` | `docs/spec/vartaql-v0.4/`, `ADR-0013` | All | `T04` | `VERIFIED` |
| `VQL03–07` (`LS01–10`) | `P2.6` | `varta-vql`, `varta-types`, `varta-catalog`, `varta-ir`, `varta-query` | Mem/Disk | `VF-002..007`, `VL26-001..018`, `L22–23` | `VERIFIED` |
| `VQL08–11` (`LS06,11–17`) | `P2.6` | `varta-sql`, `varta-core`, `varta-security`, `varta-txn`, `varta-storage` | Mem/Disk | `VF-005,006,014..017`, `VL26-019..026`, `L11` | `VERIFIED` |
| `VQL12` (`LS16`) | `P2.6` | `varta-query`, `varta-txn`, `ycsb_bench.rs` | Mem/Disk | `VF-008`, `VF-022`, `VL26-027` | `VERIFIED` |
| `VQL13` (`LS03,18`) | `P2.6` | `varta-protocol`, `varta-server`, `varta-client`, `varta-cli` | TLS | `VF-019`, `VL26-028` | `VERIFIED` (Studio `NOT VERIFIED` in CI) |
| `VQL14` | `P2.6` | `varta-security`, `varta-vql`, `varta-sql`, `varta-core` | Mem/Disk | `VF-009..012,014..015`, `VL26-022,029,030` | `VERIFIED` |
| `VQL15` | `P2.6` | `PHASE_2_6_QUALIFICATION_REPORT.md`, `validation_manifest.json` | All | `T11`, `validate_governance.py` | `VERIFIED` (`READY FOR OWNER REVIEW`) |

---

## 2. New PRD V6 Workstreams (`SQLC01–10`, `CLI01–10`, `VARF T00–13` — `PLANNED`)

| ID Family | Phase | Target Crates / Tools | Mapped `VF` / Cases | Status |
|---|---|---|---|---|
| `SQLC01–07` | `P2.6` (V6 Expansion) | `varta-sql`, `varta-ir`, `varta-catalog`, `varta-server`, `tools/varf` | `VF-029`, `SQLLogicTest`, PG differential oracle | `PLANNED` (`SQLC01` `UNRESOLVED_NORMATIVE_ACCESS` on ISO text) |
| `SQLC08–10` | `P3+` (Gated) | `varta-sql`, `varta-server` (`M17` PG wire), connectors | `VF-029`, `VF-031` | `PLANNED` (Gated on P3 `GO`) |
| `CLI01–10` | `P2.6` (under `VQL13`/`14`) | `varta-cli`, `varta-client`, `varta-server` | `VF-028`, `VF-031` | `PARTIAL` (`VQL13` base `--language-version`/`format` done; `\meta`, profiles, table/CSV, PTY suites `PLANNED`) |
| `VARF T00–12` | `P0–P2.6` | `tools/varf/`, `.github/workflows/` | `VF-001–024`, `VF-028–032` | `PLANNED` (existing Rust suites active; unified `varf` runner & `VF-030`/`032` `PLANNED`) |
| `VARF T13` | `P3+` (Gated) | `tools/varf/` + distributed/FMC harnesses | `VF-025`, `VF-026`, `VF-027` | `PLANNED` (Gated on P3 `GO`) |

---

## 3. Preserved Future Roadmap (`P3A/P3B/P3C/P3-FMC/P4A/P4B/P5` — `PLANNED`)

All existing Phase 3–5 identifiers (`M14–M21`, `EP01–EP06`, `TD01–TD07`, `AI01–AI05`, `UP01–UP04`, `RD01–RD05`, and `FMC01–FMC10`) remain **`PLANNED`** and **`NOT RUN`** in [IMPLEMENTATION_PLAN.md](../IMPLEMENTATION_PLAN.md) and [TEST_MATRIX.md](../TEST_MATRIX.md), strictly gated behind Phase 2.5 + Phase 2.6 + PRD V6 owner approval.

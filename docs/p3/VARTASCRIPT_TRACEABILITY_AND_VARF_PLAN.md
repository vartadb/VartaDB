# VartaScript Requirements Traceability & VARF Qualification Plan

**Status:** `PROPOSED` (`PLAN_AND_DRAFT` on `p3/ep03-vartascript-spec`)  
**Scope:** Maps `VS01–VS20` and all `62` `VST-*` conformance test groups (`G01–G06` fixtures) from [VartaScript_Conformance_and_Testing_Specification.md](../plan/VartaScript_Conformance_and_Testing_Specification.md) into PRD V6 §10C (`EP03`) and `VARF` (`T00–T13`, `VF-001–032`) without renumbering existing IDs.

---

## 1. Subordinate Requirement Traceability (`VS01–VS20`)

| Req ID | PRD V6 Anchor | EP03 Slice | VARF Domains (`VF-*`) | `VST-*` Groups | Gate / Status |
|---|---|---|---|---|---|
| `VS01` | §10C (`EP03`) | `EP03-A` | `VF-001`, `VF-005`, `VF-024` | `VST-L01..L06` | `PROPOSED` |
| `VS02` | §10C (`EP03`) | `EP03-B` | `VF-001`, `VF-005` | `VST-T01..T03`, `VST-T06..T07` | `PROPOSED` |
| `VS03` | §10C (`EP03`) | `EP03-B` | `VF-001`, `VF-005` | `VST-T04`, `VST-T05` | `PROPOSED` |
| `VS04` | §10C (`EP03`) | `EP03-B` | `VF-001`, `VF-005` | `VST-C01..C03` | `PROPOSED` |
| `VS05` | §10C (`EP03`) | `EP03-B` | `VF-001`, `VF-005`, `VF-013` | `VST-C03` | `PROPOSED` |
| `VS06` | §10C (`EP03`) | `EP03-B` | `VF-001`, `VF-005` | `VST-C04`, `VST-C05` | `PROPOSED` |
| `VS07` | §10C (`EP03`) | `EP03-C` | `VF-004`, `VF-005`, `VF-020` | `VST-Q01..Q04`, `VST-Q06..Q07` | `PROPOSED` |
| `VS08` | §10C (`EP03`) | `EP03-C` | `VF-004`, `VF-013` | `VST-Q05` | `PROPOSED` |
| `VS09` | §10C (`EP03`) | `EP03-D` | `VF-002`, `VF-003`, `VF-006..009`, `VF-026` | `VST-X01..X10` (`X10` gated on `TD03`) | `PROPOSED` |
| `VS10` | §10C (`EP03`) | `EP03-B`, `EP03-D` | `VF-001`, `VF-005`, `VF-017` | `VST-C06`, `VST-O01` | `PROPOSED` |
| `VS11` | §10C (`EP03`) | `EP03-C`, `EP03-D` | `VF-015`, `VF-016`, `VF-018`, `VF-020` | `VST-S01..S08` | `PROPOSED` |
| `VS12` | §10C (`EP03`) | `EP03-A`, `EP03-B` | `VF-001`, `VF-024`, `VF-027` | `VST-C07`, `VST-C08`, `VST-S07` | `PROPOSED` |
| `VS13` | §10C (`EP06` boundary) | `EP03-C` / `EP06` | `VF-004`, `VF-012`, `VF-016` | `VST-D01..D06` | `GATED (EP06)` |
| `VS14` | §10C (`EP03`) | `EP03-D` | `VF-010`, `VF-011`, `VF-019`, `VF-022` | `VST-X07`, `VST-X08`, `VST-X09`, `VST-D04` | `PROPOSED` |
| `VS15` | §10C (`EP04`/`EP05` boundary) | `EP04` / `EP05` | `VF-006`, `VF-010`, `VF-022` | `VST-E01..E04` | `GATED (EP04/05)` |
| `VS16` | §10C (`EP03`) | `EP03-B`, `EP03-D` | `VF-013`, `VF-014`, `VF-023`, `VF-025` | `VST-C03`, `VST-O02`, `VST-O05` | `PROPOSED` |
| `VS17` | §10C (`EP03`) | `EP03-B` | `VF-001`, `VF-005`, `VF-024` | `VST-C01..C08`, `VST-L*`, `VST-T*` | `PROPOSED` |
| `VS18` | §10C (`EP03`) | `EP03-E` | `VF-019`, `VF-027`, `VF-028` | `VST-O01`, `VST-O02` | `PROPOSED` |
| `VS19` | §10C (`EP03`) | `EP03-E` | `VF-027`, `VF-028`, `VF-031` | `VST-O03`, `VST-O04` | `PROPOSED` |
| `VS20` | §10C (`EP03`) | `EP03-E` | `VF-023..032` | `VST-O04..O06` | `PROPOSED` |

---

## 2. Complete 62-Group `VST-*` VARF Mapping

Every `VST-*` group maps to existing `VARF` domains (`VF-001..032`) and work packages (`T03..T13`) without creating duplicate top-level `VF-*` IDs:

| `VST` Range (Count) | Profile / Gate | VARF Package | Primary `VF-*` Domains | Golden Fixtures / Notes |
|---|---|---|---|---|
| `VST-L01..L06` (6) | `VS-CORE` (`EP03-A`) | `T03`, `T04`, `T09` | `VF-001`, `VF-005`, `VF-024` | UTF-8, 4-space indent, escapes, literals, keywords, bounded lex/parse |
| `VST-T01..T07` (7) | `VS-CORE` (`EP03-B`) | `T03`, `T04` | `VF-001`, `VF-005` | `G01` (`0.1+0.2`, `HALF_EVEN`/`HALF_UP`/`DOWN`), `Int` overflow, `Option`, `List`, `record`, `Date`/`Timestamp` |
| `VST-C01..C08` (8) | `VS-CORE` (`EP03-B`) | `T03`, `T05`, `T09` | `VF-001`, `VF-005`, `VF-013`, `VF-024` | `G02` (`limit`), `G03` (effect lattice), `G04` (`UserError`), `range`, `break`/`continue`, PIR verifier, const-fold equivalence |
| `VST-Q01..Q07` (7) | `VS-DB` (`EP03-C`) | `T03`, `T04`, `T07`, `T08` | `VF-004`, `VF-005`, `VF-013`, `VF-020` | `G05` (`:name` binding), static SQL/VartaQL templates, DDL/multi-stmt rejection, row/byte stream caps, schema invalidation |
| `VST-X01..X10` (10) | `VS-DB` (`EP03-D`) | `T05`, `T06`, `T07` | `VF-002`, `VF-003`, `VF-006..011`, `VF-019`, `VF-022`, `VF-026` | `G06` atomic transfer, RYOW, `M15` SSI, `TD02` rules, `FK/CHECK/UNIQUE`, branches, fault injection, CDC/audit; `X09` gated on retry contract; **`X10` gated on `TD03` acceptance** |
| `VST-S01..S08` (8) | `VS-DB` (`EP03-C/D`) | `T07`, `T09` | `VF-015..018`, `VF-020`, `VF-024` | Invoker RBAC, tenant isolation, field masking (no oracle), SQL injection/alias bypass, redaction, quotas, PIR/VM fuzz |
| `VST-D01..D06` (6) | `VS-DEPLOY` (`EP06`) | `T06`, `T07`, `T13` | `VF-010..012`, `VF-016`, `VF-021` | **DEFERRED / GATED on `EP06`**: persistent modules, `EXECUTE` grants, atomic activation, recovery, backup/upgrade |
| `VST-E01..E04` (4) | `VS-TRIGGER` (`EP04`) / `VS-ASYNC` (`EP05`) | `T05`, `T06`, `T13` | `VF-006`, `VF-010`, `VF-022` | **DEFERRED / GATED on `EP04`/`EP05`**: row triggers (`E01–E02`) & outbox/leases/DLQ (`E03–E04`) |
| `VST-O01..O06` (6) | `ALL` (`EP03-E`) | `T02`, `T08`, `T10`, `T11`, `T12` | `VF-023`, `VF-025..032` | Sanitized diagnostics, bounded metrics, `/v1/capabilities` negotiation, regression, perf/soak, release safety & VARF manifest |

---

## 3. Compiler & Runtime Performance Qualification Plan (`VST-O05`)

All `EP03` benchmarks follow `VARF` `T08` / `VF-023` rules (identical hardware, seed, durability, audit/CDC config, p50/p95/p99/p99.9, RSS, CPU, disk, 0 unexpected errors):

1. **Cold & Warm Compile Latency:** Single-module compile time (lexer + parser + type/effect + PIR verify) across small (`< 1 KiB`), medium (`32 KiB`), and max-budget (`256 KiB`) `.vts` files, plus module cache hit/eviction latency.
2. **Pure VM Overhead:** Arithmetic/loop microbenchmarks comparing PIR interpreter vs native Rust reference within the `1M` fuel envelope.
3. **DB-Bridge Procedure vs Direct SQL/VartaQL:** Compare `transfer` (`G06`) and point-lookup (`get_account`) procedures against equivalent direct SQL/VartaQL transactions under SI and `M15` SSI + `TD02` rules to measure host-bridge overhead.
4. **Sustained 60-Minute Soak (`EP03-E`):** Encrypted full-engine workload mixing VartaScript read/write procedures, `TD02` rules, `M15` SSI conflicts, MVCC GC, durable `ADR-0016` audit, `ADR-0017` CDC, bounded module cache eviction, and post-soak encrypted checkpoint reopen.
5. **Coverage-Guided Fuzzing (`T09` / `VF-024`):** Dedicated GNU-target libFuzzer targets for VartaScript lexer/parser and PIR verifier (`>= 900s` per target, zero crashes) added in `EP03-A`/`EP03-B`.

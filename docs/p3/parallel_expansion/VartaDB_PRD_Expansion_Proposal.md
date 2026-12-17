# VartaDB PRD Expansion Proposal (For Owner Review)

**Track:** `C` (`p3/parallel-prep`) | **Status:** `PROPOSED` (Canonical `docs/plan/VartaDB_PRD_V6.md` **NOT** modified)  
**Purpose:** Propose scoped PRD additions for MySQL compatibility, `VartaCache`, `VartaMigrate`, Cost-Based Optimizer/`EXPLAIN ANALYZE`, and Staged `VARF` Scale (`1 GB`–`1 PB`) for Project Owner review.

---

## 1. Proposed PRD Additions

| Proposal ID | Target PRD Section | Proposed Addition | Rationale |
|---|---|---|---|
| **PRD-EXP-01** | `§7A / §8` (Wire Protocols) | Add **MySQL Wire Compatibility (`varta-mysqlwire`)** as a post-`M17` (`P3C`/`P3A` dependent) optional wire frontend supporting PHP `mysqli`/`PDO`, WordPress, and WooCommerce profiles while preserving native VartaQL and VartaDB SQL. | Expands web/CMS ecosystem adoption without compromising the single `varta-ir` engine or `varta-security` policy choke point. |
| **PRD-EXP-02** | `§6 / §10A` (Adjacent Services) | Add **VartaCache (`varta-cache`, `RESP2`/`RESP3`)** as a strictly separated, ephemeral, bounded-memory caching & pub/sub service. | Provides Redis-compatible caching with explicit architectural prohibition against storing authoritative DB or `FMC` ledger records. |
| **PRD-EXP-03** | `§8 / §11` (Operations & Onboarding) | Add **VartaMigrate (`varta-migrate`)** for read-only-source discovery, strict type mapping, dry-run, keyset resumable import, and SHA-256 checksum verification across PG/MySQL/SQLite/JSON/CSV. | Reduces onboarding friction while guaranteeing source-DB read-only safety and deterministic data integrity. |
| **PRD-EXP-04** | `§7 / §11` (Query Engine) | Formalize **Cost-Based Query Optimizer (`varta-query`)**: sampled histograms/NDV, DP/greedy join ordering, predicate pushdown, `Catalog::version()`-keyed plan cache, `EXPLAIN ANALYZE`, and encrypted hash/agg spill. | Required for predictable `SQLC08` multi-join/window performance and competitive PG/Oracle parity. |
| **PRD-EXP-05** | `§13` (`VARF` Scale) | Add **Staged Scale Qualification (`1 GB`–`1 PB`)** explicitly separating `PHYSICAL`, `SIMULATED`, and `ANALYTICAL` tiers and prohibiting unaudited TPC claims. | Enables transparent enterprise capacity planning while preventing misleading hardware/benchmark claims. |

---

## 2. Owner Decision Checklist
- [ ] Approve/defer `PRD-EXP-01` (`varta-mysqlwire`)
- [ ] Approve/defer `PRD-EXP-02` (`VartaCache` with strict DB separation)
- [ ] Approve/defer `PRD-EXP-03` (`VartaMigrate`)
- [ ] Approve/defer `PRD-EXP-04` (Cost-Based Optimizer & `EXPLAIN ANALYZE`)
- [ ] Approve/defer `PRD-EXP-05` (Staged `VARF` Scale Policy)
- [ ] Supply `SQLC01` ISO/IEC 9075:2023 normative table or formal scope waiver (`Track L`)
- [ ] Assign Independent Human Reviewer for `P07`/`T11` (`Track L`)

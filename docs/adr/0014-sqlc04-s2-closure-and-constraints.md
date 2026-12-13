# ADR-0014: SQLC04 S2 Closure, Shared IR Extensions, and SQL DDL/Constraints

- **Status:** `ACCEPTED` *(2026-12-13 — Authorized via Owner Decision `OD-15`)*
- **Date:** `2026-12-13`
- **Governing Authority:** [VartaDB_PRD_V6.md §7A](VartaDB_PRD_V6.md), [VartaDB_SQL2023_Conformance_Specification.md](../plan/VartaDB_SQL2023_Conformance_Specification.md), `OD-15`

---

## 1. Context

Owner Decision `OD-15` authorizes `T04` and `SQLC04` to close the remaining SQL S2 requirements (`HAVING`, `DISTINCT`, `OFFSET`, `NULLS FIRST|LAST`, set operations `UNION`/`INTERSECT`/`EXCEPT`, scalar/`IN`/`EXISTS` & correlated subqueries, nonrecursive `WITH` CTEs, `RIGHT`/`FULL`/`CROSS JOIN`, arbitrary/composite `PRIMARY KEY`, `UNIQUE`, `CHECK`, and `FOREIGN KEY` constraints) over the single shared `varta-ir` pipeline. `OD-15` mandates an ADR covering catalog persistence, index behavior, migration compatibility, transaction atomicity, and crash recovery before modifying SQL DDL and constraints.

---

## 2. Decisions

1. **Shared IR Pipeline (`varta-ir`):**
   - `HAVING` lowers to `IrStage::Filter` immediately following `IrStage::Aggregate`.
   - `DISTINCT` lowers to `IrStage::Distinct` using `SemanticMode::Sql` (`Null` == `Missing`).
   - `OFFSET` lowers to `IrStage::Offset(LimitSpec)`; `IrOrderKey` adds `nulls_first: Option<bool>`.
   - `UNION`/`INTERSECT`/`EXCEPT` (`ALL` or deduplicated) lower to `IrStage::SetOp { op: SetOpKind, all: bool, right: Box<IrQuery> }`.
   - Nonrecursive `WITH` CTEs (`IrQuery.ctes`) and indexed subqueries (`IrQuery.subqueries`) are authorized recursively at `authorize_ir_and_acquire_tenant` before planning/execution, ensuring zero RBAC, tenant, or hidden-field bypass.
   - `RIGHT`, `FULL`, and `CROSS JOIN` extend `JoinType` inside the bounded `HashJoin` operator (`max_scanned_rows` enforced).
2. **Catalog Persistence & Migration Compatibility (`varta-catalog`):**
   - `CollectionSchema` (`version: u32`, `fields`, `strict`, `constraints: BTreeMap<String, FieldConstraint>`) is already persisted in `Manifest` / `CheckpointState` / WAL `StorageOp::CreateCollection` frames.
   - Arbitrary single-column or composite `PRIMARY KEY (c1, ...)` and `UNIQUE (c1, ...)` in SQL `CREATE TABLE` register a unique `IndexDef` (`IndexDef { fields, unique: true }`) via `StorageOp::CreateIndex` in the same atomic DDL persistence step, preserving internal `_id` row identity (auto-generated UUID when `_id` is not supplied by `INSERT`).
   - `CHECK (...)` and `FOREIGN KEY (...) REFERENCES parent(col)` map into `CollectionSchema.constraints` (`FieldConstraint`), persisted inside `CollectionSchema` without breaking existing VDBS/WAL format versions.
3. **Index Behavior, Transaction Atomicity & Crash Recovery:**
   - DDL (`CREATE TABLE` + PK/UNIQUE indexes) commits atomically under the single serialized DDL lock (`persist_ddl_ops`) and replays deterministically from WAL/checkpoints on reopen.
   - `UNIQUE`, `CHECK`, and `FOREIGN KEY` constraints are checked on `Transaction::commit` (and staged writes) against the active MVCC snapshot + write set, rolling back atomically on any `ConstraintViolation` or `AlreadyExists` with zero partial writes.
   - `ON DELETE CASCADE` / `SET NULL` referential actions remain `UNSUPPORTED_FEATURE` (restricted mode / fail-closed `ConstraintViolation` on referenced parent delete) until separately specified.

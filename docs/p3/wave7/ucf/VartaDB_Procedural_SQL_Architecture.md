# VartaDB — Procedural SQL Architecture (`VartaScript`, `PL/SQL`, `T-SQL`, `SQL PL`)

**Document ID:** `UCF-PROC-001`  
**Decision Reference:** `OD-P3-W7-UCF-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED`  
**Preserved Boundaries:** `EP03-B` (`varta-script` PR #5 `IMPLEMENTED_NOT_RELEASED`), `EP03-C` (`OD-EP03C-01-A1`, `OD-EP03C-02`, `OD-EP03C-03`), `EP03-D` (`WRITE` execution), `ADR-0022` (`varta-script` depends ONLY on `varta-types`)  

---

## 1. Unified Procedural Architecture

Rather than building separate interpreters for `PL/SQL`, `T-SQL`, `SQL PL`, and `VartaScript`, **all procedural SQL dialects compile into `varta-script` Portable Intermediate Representation (`PIR`)** and execute inside a single bounded, deterministic `ScriptHost` VM:

```text
  PL/SQL (Oracle) ──┐
  T-SQL (MSSQL)   ──┼──► Dialect Procedural Compiler ──► varta-script PIR
  SQL PL (Db2)    ──┤       (in varta-sql / adapter)        │
  VartaScript     ──┘                                       ▼
                                                   ScriptHost VM (EP03-B/C/D)
                                                    - Fuel & Memory Budgets
                                                    - CompileBinder (varta-ir)
                                                    - varta-txn + varta-security
```

**Core Invariant (`ADR-0022`):** `crates/varta-script/Cargo.toml` continues to depend **exclusively on `varta-types`**. Dialect frontends (`PL/SQL`, `T-SQL`, `SQL PL`) lower ASTs into `varta-script` PIR outside `varta-script`, preserving the `900s` ASan-fuzzed PIR decoder boundary.

---

## 2. Shared vs. Vendor-Specific Semantics Matrix

| Capability | Shared (`varta-script` PIR + `ScriptHost`) | Vendor-Specific Compiler Lowering |
|---|---|---|
| **Control Flow & Loops** | `IF/ELSE`, `WHILE`, `LOOP/EXIT`, `FOR` cursor iteration, `CALL`/`RETURN`. | Syntax sugar (`LOOP ... END LOOP`, `WHILE ... BEGIN ... END`, `FOR v AS c CURSOR FOR ...`). |
| **SQL Binding** | `CompileBinder` -> `varta-ir` (`sql.query` / `sql.exec` / `vartaql.query` / `vartaql.exec`). | Parameter sigils (`:p` Oracle, `@p` T-SQL, `p` / `?` SQL PL) + `DateSemantics` (`OD-EP03C-01-A1`). |
| **Exception Handling** | Structured PIR `TRY / CATCH / THROW(ErrorCode, SQLSTATE, vendor_code)`. | **PL/SQL:** `EXCEPTION WHEN NO_DATA_FOUND \| TOO_MANY_ROWS \| OTHERS` (auto-rollback of failed statement, block continues).<br>**T-SQL:** `BEGIN TRY ... END TRY BEGIN CATCH ... END CATCH` + `XACT_ABORT` + `XACT_STATE()`.<br>**SQL PL:** `DECLARE CONTINUE \| EXIT HANDLER FOR SQLEXCEPTION \| NOT FOUND`. |
| **Transactions** | `varta-txn` (`SAVEPOINT`, `COMMIT`, `ROLLBACK`, `client_req_id` dedup). | **Oracle:** Implicit savepoint per statement; `PRAGMA AUTONOMOUS_TRANSACTION` creates an isolated sub-`Transaction` (explicitly gated).<br>**T-SQL:** `@@TRANCOUNT` nesting; `ROLLBACK TRAN` resets `@@TRANCOUNT = 0`.<br>**SQL PL:** `SAVEPOINT ... ON ROLLBACK RETAIN CURSORS`. |
| **Packages & Modules** | `PackageDef` in `varta-catalog` + session-scoped package state map in `ScriptHost`. | **Oracle:** `CREATE PACKAGE [BODY]` + package initialization block + `DBMS_OUTPUT` / `DBMS_LOB` / `UTL_RAW` host traits.<br>**T-SQL:** `CREATE PROCEDURE` with `OUTPUT` params + multi-result-set streaming.<br>**SQL PL:** `CREATE MODULE` / `CREATE PROCEDURE` (`IN`/`OUT`/`INOUT`). |

---

## 3. Preserving `EP03-C` & `EP03-D` Security & Recovery Boundaries

1. **`EP03-C` (`READ`) vs `EP03-D` (`WRITE`) Gate:**
   - `EP03-C` strictly permits `READ` routines (`sql.query` / `vartaql.query`) inside caller transactions.
   - `DML`/`WRITE` procedural bodies (`PL/SQL` `INSERT/UPDATE/DELETE`, `T-SQL` `OUTPUT`, `SQL PL` mutations) remain gated behind **`EP03-D`** and **`OD-EP03C-02`** (zero silent VM auto-retry on `UnknownCommit` / `40001`; explicit `client_req_id` required for idempotent replay).
2. **`OD-EP03C-03` Exclusion Gate:**
   - `TD03` (`VartaUndo` / `UNDO`), `EP04` (triggers), `EP05`/`EP06`, and `VartaCache` mutations remain **strictly excluded** from `EP03-C` and fail closed (`ErrorCode::UnsupportedFeature`) in `CompileBinder`.
   - WAL recovery **never** re-executes `varta-script` PIR; only deterministic storage mutations committed to `VDBS` v2 / WAL are replayed.
3. **Security & Resource Bounds:**
   - Default execution mode is **`SECURITY INVOKER`** (`authorize_ir_and_acquire_tenant` + `RowFieldPolicy` enforced on every embedded SQL statement).
   - `SECURITY DEFINER` (`AUTHID DEFINER` in Oracle / `EXECUTE AS` in T-SQL) requires explicit RBAC grant, attenuates privileges to the definer's tenant/role, and logs caller+definer identity to `ChainedAuditLog` (`ADR-0016`).
   - Every invocation is bounded by `ScriptHost` fuel (`1,000,000` ops default), memory cap, recursion depth, and wall-clock deadline (`5s` default).

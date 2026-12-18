# VartaDB — Microsoft SQL Server (T-SQL / TDS) Compatibility Specification

**Document ID:** `UCF-MSSQL-001`  
**Decision Reference:** `OD-P3-W7-UCF-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED` (Target Maturity: **`C4`**; Enterprise-Gated)  
**Baseline:** `SQL Server 2019 / 2022` (`TDS 7.4+`) | `v0.2.0-alpha.1` / `0.2.0-dev` (`Apache-2.0` Core + `VartaLicense`)  

---

## 1. Scope & Target Drivers

- **Target Drivers:** Microsoft JDBC Driver for SQL Server (`mssql-jdbc`), ODBC Driver 18 for SQL Server, `.NET` `Microsoft.Data.SqlClient`, Python `pyodbc` / `pymssql`, Go `microsoft/go-mssqldb`.
- **Wire Protocol:** Clean-room **`varta-tdswire-proto`** implementing **TDS 7.4+** (`PRELOGIN` + TLS 1.3, `LOGIN7`, `SQL_BATCH`, `RPC` `sp_executesql` / `sp_prepare` / `sp_execute`, `ATTENTION` cancellation, `ENVCHANGE`, `DONE` / `DONEPROC`, `ERROR` token).
- **Authentication:** SQL Server Authentication (`LOGIN7` username/password mapped to `varta-security` Argon2/RBAC). Windows Integrated Auth (`SSPI`/`Kerberos`) is `PLANNED` (OIDC/mTLS recommended; NTLM rejected fail-closed).

---

## 2. T-SQL Dialect & Execution Semantics (`SqlDialect::SqlServer`)

| Feature Area | T-SQL Syntax / Behavior | `varta-sql` / `varta-ir` / `varta-query` Mapping | Fail-Closed Rule |
|---|---|---|---|
| **Identifiers & Quoting** | `[schema].[object]` bracket quoting + `QUOTED_IDENTIFIER ON` (`""`) | Normalized in `varta-sql` lexer under `SqlDialect::SqlServer`. | Unmatched `[` -> syntax error `Msg 102`. |
| **`IDENTITY(seed, inc)`** | Auto-increment column + `SCOPE_IDENTITY()`, `@@IDENTITY` | Backed by durable `SequenceDef` in `varta-catalog`; `SCOPE_IDENTITY()` tracked per procedural/session scope. | Explicit insert into `IDENTITY` without `SET IDENTITY_INSERT ON` -> `Msg 544`. |
| **`TOP (n) [PERCENT] [WITH TIES]`** | `SELECT TOP (n) ... ORDER BY ...` | Bound to `IrLimit` (with `WITH TIES` peer-equality extension in `varta-query`). | Negative `TOP` -> `Msg 1060`; `PERCENT` unsupported initially -> `UnsupportedFeature`. |
| **`OUTPUT` Clause** | `INSERT/UPDATE/DELETE ... OUTPUT INSERTED.*, DELETED.*` | Bound to `IrReturning` (shared physical mechanism with PG `RETURNING`). | `OUTPUT INTO` to external linked server -> `UnsupportedFeature`. |
| **Temp Tables (`#t`, `##t`)** | `#local_temp` (session-scoped) & `##global_temp` (instance-scoped) | `#t` stored in session-isolated ephemeral catalog namespace (auto-dropped on disconnect); `##t` in shared catalog with TTL/refcount. | Cross-tenant `##t` blocked by `TenantManager` isolation. |
| **Types** | `BIT`, `TINYINT`/`SMALLINT`/`INT`/`BIGINT`, `DECIMAL(p,s)`, `MONEY`, `UNIQUEIDENTIFIER`, `NVARCHAR(n\|MAX)`, `VARBINARY(n\|MAX)`, `DATETIME2`, `DATETIMEOFFSET`, `DATE` | `DATE` uses `DateSemantics::CalendarDate`; `DATETIME2` -> `Timestamp`; `UNIQUEIDENTIFIER` -> `Value::Bytes(16)`/`Uuid`; `BIT` -> `Value::Bool`. | `XML`, `GEOGRAPHY`, `HIERARCHYID`, `SQL_VARIANT` -> `UnsupportedFeature`. |
| **Variables & Batches** | `@local_var`, `@@ROWCOUNT`, `@@TRANCOUNT`, `@@ERROR`, `GO` batch separator | `@var` bound in `varta-script` / `sp_executesql` RPC; `GO` handled by client/CLI batch splitter. | Unbound `@var` -> `Msg 137`. |

---

## 3. System Catalogs (`sys.*` & `INFORMATION_SCHEMA`)

`SystemCatalogProvider` in `varta-core` projects read-only SQL Server metadata views from `varta-catalog` (respecting RBAC & `TenantManager`):
- `sys.databases`, `sys.schemas`, `sys.tables`, `sys.columns`, `sys.types`, `sys.indexes`, `sys.index_columns`, `sys.objects`, `sys.identity_columns`, `sys.procedures`, `sys.parameters`.
- `INFORMATION_SCHEMA.TABLES`, `INFORMATION_SCHEMA.COLUMNS`, `INFORMATION_SCHEMA.ROUTINES`.

---

## 4. Transactions, Error Semantics & Stored Procedures

1. **Transaction Modes:**
   - Explicit `BEGIN TRAN[SACTION]`, `COMMIT [TRAN]`, `ROLLBACK [TRAN]`, `SAVE TRAN[SACTION] <name>` mapped directly to `varta-txn` (`SAVEPOINT` / `ROLLBACK TO SAVEPOINT`).
   - `@@TRANCOUNT` incremented on nested `BEGIN TRAN` (outermost `COMMIT` commits; `ROLLBACK TRAN` without savepoint rolls back entire transaction and resets `@@TRANCOUNT = 0`).
   - `SET IMPLICIT_TRANSACTIONS ON|OFF` supported per session.
2. **Error Semantics & `XACT_ABORT`:**
   - `SET XACT_ABORT ON` (recommended default for `TRY...CATCH`) dooms/rolls back the active transaction on runtime error.
   - `BEGIN TRY ... END TRY BEGIN CATCH ... END CATCH` maps `ERROR_NUMBER()`, `ERROR_MESSAGE()`, `ERROR_STATE()`, `ERROR_SEVERITY()`, and `XACT_STATE()` (`1` active, `-1` uncommittable, `0` none) inside `varta-script` PIR.
3. **Stored Procedures:**
   - `CREATE PROCEDURE [schema].[name] @p1 INT, @p2 NVARCHAR(100) OUTPUT AS ...` compiled to `varta-script` PIR with `OUTPUT` parameter marshaling over TDS `RPC` `RETURNVALUE` tokens.
   - `NOLOCK` / `READUNCOMMITTED` table hints: **never** allow dirty reads across MVCC (`varta-txn` Snapshot Isolation / `M15` SSI invariant); either rejected fail-closed or mapped to Snapshot Read with explicit audit warning (`C4` strictness).

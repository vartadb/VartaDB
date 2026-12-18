# VartaDB — Oracle 19c Compatibility Specification

**Document ID:** `UCF-ORA-001`  
**Decision Reference:** `OD-P3-W7-UCF-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED` (Commercial Target: **`C4`**; Enterprise-Gated)  
**Baseline:** `Oracle Database 19c (19.3+)` | `v0.2.0-alpha.1` / `0.2.0-dev` (`Apache-2.0` Core + `VartaLicense` Enterprise Gate)  

---

## 1. Scope, Commercial Target & Wire Gating

- **Reference Baseline:** Oracle Database 19c (LTS).
- **Commercial Target:** **`C4` (Advanced SQL & Procedural Semantics)** for Enterprise customers migrating OLTP/ERP workloads off Oracle 19c.
- **Wire Protocol & Legal Gating:**
  - **Clean-Room `varta-orawire-proto` (TNS / Oracle Net):** Gated on clean-room protocol verification (`Apache-2.0` compatible, zero Oracle proprietary SDK/OCI redistribution).
  - **Phase-1 Access Path (Unblocked):** JDBC Thin / `python-oracledb` (Thin mode) / HTTP-SQL bridge with `dialect=oracle19c`.
  - **Proprietary `OCI` / Thick `Oracle Net`:** Explicitly **`BLOCKED` / GATED** unless clean-room TNS framing passes legal/IP review; thick-client OCI binaries are never bundled.

---

## 2. Staged Milestones (`OC-M0` .. `OC-M8`)

| Milestone | Name | Maturity | Scope & Acceptance Gate |
|---|---|---|---|
| **`OC-M0`** | **Oracle Dialect Foundation & `OD-EP03C-01-A1`** | `C1`–`C2` | `SqlDialect::Oracle19c` lexer/parser (`:bind`, `""` quoted idents), `DateSemantics::DateTimeSeconds`, `ORA-*` error code mapper. |
| **`OC-M1`** | **Oracle Core Data Types** | `C2` | `NUMBER(p,s)`, `VARCHAR2(n [BYTE|CHAR])`, `NVARCHAR2`, `CHAR`, `DATE` (sec), `TIMESTAMP[(p)] [WITH [LOCAL] TIME ZONE]`, `RAW`, `CLOB`/`BLOB` (`LOB` handle). |
| **`OC-M2`** | **`DUAL`, `ROWNUM`, Sequences & Synonyms** | `C2` | Virtual `SYS.DUAL`, `ROWNUM` pseudo-column, `CREATE/ALTER/DROP SEQUENCE` (`NEXTVAL`/`CURRVAL`), `CREATE [PUBLIC] SYNONYM`. |
| **`OC-M3`** | **Empty-String `''` vs `NULL` Policy** | `C2` | Configurable `NullEmptyStringPolicy::OracleNull` per Oracle session/schema: `''` binds as `NULL` for `VARCHAR2`/`CHAR` while preserving `RAW` empty-vs-null rules. |
| **`OC-M4`** | **Hierarchical Queries & `MERGE`** | `C3`–`C4` | `START WITH ... CONNECT BY [NOCYCLE] PRIOR ...`, `LEVEL`, `SYS_CONNECT_BY_PATH`, `ORDER SIBLINGS BY`, and full `MERGE INTO ... WHEN MATCHED / NOT MATCHED`. |
| **`OC-M5`** | **Oracle Data Dictionary Views** | `C3` | `USER_*`, `ALL_*`, `DBA_*` (`TABLES`, `TAB_COLUMNS`, `CONSTRAINTS`, `CONS_COLUMNS`, `INDEXES`, `IND_COLUMNS`, `SEQUENCES`, `SYNONYMS`, `OBJECTS`, `VIEWS`) projected from `varta-catalog` with RBAC. |
| **`OC-M6`** | **PL/SQL Core & Exception Handling** | `C4` | `DECLARE ... BEGIN ... EXCEPTION ... END;` anonymous blocks, `CREATE PROCEDURE/FUNCTION`, `NO_DATA_FOUND`/`TOO_MANY_ROWS`/`DUP_VAL_ON_INDEX`, `%TYPE`/`%ROWTYPE`, compiled to `varta-script` PIR. |
| **`OC-M7`** | **PL/SQL Packages & `DBMS_*` Built-ins** | `C4` | `CREATE PACKAGE [BODY]`, package state, `DBMS_OUTPUT`, `DBMS_LOB` (subset), `UTL_RAW` (subset), `PRAGMA AUTONOMOUS_TRANSACTION` (explicitly gated). |
| **`OC-M8`** | **Clean-Room TNS Wire & `C4` Differential Parity** | `C4`–`C5` | `varta-orawire-proto` (Thin JDBC / `python-oracledb` Thin), `varta-migrate` Oracle extractor, >= 95% `VartaLab` differential parity on `OC-M0..M7`. |

---

## 3. Data Type & Semantic Mapping (`varta-ir` / `VDBS` v2)

| Oracle 19c Type | `varta-catalog` / `varta-ir` Mapping | `VDBS` v2 Storage | Fail-Closed / Boundary Rules |
|---|---|---|---|
| `NUMBER(p, s)` / `NUMBER` | `FieldType::Decimal(p, s)` (up to 38 digits) / `Numeric` | `Value::Decimal` | Precision > 38 or overflow -> `ORA-01438` (`NumericOverflow`). |
| `VARCHAR2(n [BYTE\|CHAR])` | `FieldType::Varchar { max_len, unit }` | `Value::String` (UTF-8) | `''` coerced to `Value::Null` under `OracleNull` policy; length > `n` -> `ORA-12899`. |
| `NVARCHAR2(n)` / `NCHAR(n)` | `FieldType::NVarchar { max_chars }` | `Value::String` (UTF-8) | Character-length enforced regardless of `NLS_LENGTH_SEMANTICS`. |
| `DATE` | `FieldType::DateTimeSeconds` (`OD-EP03C-01-A1`) | `Value::Timestamp` (`subsec == 0`) | Preserves `YYYY-MM-DD HH24:MI:SS` to 1-second resolution; zero silent truncation. |
| `TIMESTAMP[(p)]` | `FieldType::Timestamp` | `Value::Timestamp` | Fractional seconds `0..9` (nanosecond/millisecond precision). |
| `RAW(n)` | `FieldType::Bytes { max_len }` | `Value::Bytes` | Length > `n` -> `ORA-12899`. |
| `CLOB` / `BLOB` | `FieldType::Clob` / `FieldType::Blob` | `Value::String` / `Value::Bytes` (chunked `VDBS` v2) | Bounded by `PolicyLimits.max_memory_bytes`; `BFILE` -> `ErrorCode::UnsupportedFeature`. |

---

## 4. Key Oracle Semantics & Fail-Closed Boundaries

1. **`NULL` vs Empty String (`''`):**
   - Controlled strictly by `DialectProfile::Oracle19c` (`NullEmptyStringPolicy::OracleNull`) inside `varta-ir` binder and `varta-query` expression evaluator (`'' IS NULL` is `TRUE`, `'a' || NULL` is `'a'`). Native SQL / PG / VartaQL sessions remain unaffected (`'' != NULL`).
2. **Sequences (`NEXTVAL` / `CURRVAL`):**
   - Implemented as durable catalog objects in `varta-catalog` + atomic sequence log entries in `varta-txn`/`varta-storage` (non-transactional monotonic increment on `NEXTVAL`, session-scoped `CURRVAL`, `ORA-08002` if `CURRVAL` called before `NEXTVAL`).
3. **Synonyms & `DUAL`:**
   - `varta-ir` resolves `SYNONYM` chains (cycle-checked, max depth 8 -> `ORA-01775`) and `SYS.DUAL` (1-row, 1-column `DUMMY = 'X'`).
4. **`ROWNUM` & `CONNECT BY`:**
   - `ROWNUM` is assigned pre-`ORDER BY` (matching Oracle 19c semantics), while `OFFSET ... FETCH FIRST N ROWS ONLY` executes post-`ORDER BY`.
   - `CONNECT BY` enforces `max_recursion_depth` (default `1024`, cycle detection `ORA-01436` unless `NOCYCLE` is specified).
5. **Unsupported Oracle Features (Fail-Closed):**
   - `DBLINK`, `XMLType`, `SDO_GEOMETRY`, `FLASHBACK` (beyond VartaDB PITR), `RAC` cache-fusion, and `OCI` thick C-ABI are explicitly rejected with `ErrorCode::UnsupportedFeature` / `ORA-00900`–`ORA-03001`.

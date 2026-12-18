# VartaDB — IBM Db2 Compatibility Specification

**Document ID:** `UCF-DB2-001`  
**Decision Reference:** `OD-P3-W7-UCF-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED` (Target Maturity: **`C3`–`C4`**; Enterprise-Gated)  
**Baseline:** `IBM Db2 LUW 11.5+` (P1) | `Db2 for z/OS` (P2) | `Db2 for i` (P3)  

---

## 1. Platform Priority & Scope

VARTA BRIDGE targets the IBM Db2 family in strict priority order:

| Priority | Platform | Target Workload & Drivers | Maturity Target | Status |
|---|---|---|---|---|
| **P1** | **IBM Db2 LUW (`11.5+`)** | Linux/Unix/Windows enterprise OLTP, banking/insurance cores (`ibm_db`, JDBC `db2jcc4`, ODBC/CLI). | **`C4`** | `PROPOSED` |
| **P2** | **IBM Db2 for z/OS (`v12/v13`)** | Mainframe-offload SQL/DRDA clients, `CURRENT_DATE`/`CURRENT_TIMESTAMP`, EBCDIC-to-UTF-8 CCSID mapping. | **`C3`** | `PROPOSED` (after P1) |
| **P3** | **IBM Db2 for i (`7.4/7.5`)** | System i / AS400 SQL naming (`lib/file` vs `schema.table`) & `RRN()` read-only projection. | **`C2`–`C3`** | `PLANNED` (after P2) |

---

## 2. Wire Protocol: Clean-Room `DRDA / DDM` (`varta-drdawire-proto`)

- **Protocol:** Clean-room Rust implementation of Distributed Relational Database Architecture (`DRDA` Level 3/4) & Distributed Data Management (`DDM`) over TCP/TLS (`50000` default port):
  - `EXCSAT` (Exchange Server Attributes), `ACCSEC` / `SECCHK` (`USRID`/`PASSWORD` -> `varta-security`, `EUSRIDPWD` AES-encrypted password), `ACCRDB` (Access RDB).
  - `EXCSQLIMM` (Execute Immediate), `PRPSQLSTT` (Prepare), `EXPSQLSTT` (Execute), `OPNQRY` / `CNTQRY` / `CLSQRY` (Cursor Fetch), `RDBCMM` (Commit), `RDBRLLBCK` (Rollback).
- **CCSID / Encoding:** All incoming EBCDIC/CCSID-tagged character streams (`CCSID 37`, `1208`) are normalized to UTF-8 at the `varta-drdawire-proto` boundary; invalid byte sequences fail closed (`SQLSTATE 22021`).

---

## 3. Db2 Data Types, SQL Dialect & Catalogs

### 3.1 Data Type Mapping
- **`DECFLOAT(16|34)`:** Mapped to `varta-types::Decimal` (IEEE 754-2008 decimal floating-point semantics; `NaN`/`Infinity` rejected fail-closed if target column is standard `DECIMAL`, or tracked as `Decfloat` metadata).
- **`GRAPHIC(n)` / `VARGRAPHIC(n)` / `DBCLOB`:** Double-byte character strings mapped to `Value::String` (UTF-8) with **character-count** enforcement (`n` characters, not bytes).
- **`SMALLINT` / `INTEGER` / `BIGINT` / `DECIMAL(p,s)` / `DATE` / `TIME` / `TIMESTAMP(p)` / `BLOB` / `CLOB`:** Mapped to `varta-ir` canonical types (`DATE` uses `DateSemantics::CalendarDate`).

### 3.2 Db2 SQL Dialect (`SqlDialect::Db2`)
- `SYSIBM.SYSDUMMY1` virtual 1-row table (`SELECT 1 FROM SYSIBM.SYSDUMMY1`).
- `FETCH FIRST n ROWS ONLY` and `OPTIMIZE FOR n ROWS` (hint accepted, non-binding).
- `MERGE INTO ... WHEN MATCHED / NOT MATCHED` (shared physical `IrMerge`).
- `VALUES (...)` standalone table-value constructor and `GENERATED ALWAYS AS IDENTITY`.
- `SQLSTATE` & `SQLCODE` mapping (`+100` / `02000` Not Found, `-803` / `23505` Unique Violation, `-911` / `40001` Deadlock/Serialization Failure).

### 3.3 System Catalogs (`SYSCAT.*` & `SYSIBM.*`)
`SystemCatalogProvider` exposes read-only `SYSCAT.TABLES`, `SYSCAT.COLUMNS`, `SYSCAT.INDEXES`, `SYSCAT.INDEXCOLUSE`, `SYSCAT.TABCONST`, `SYSCAT.SEQUENCES`, `SYSCAT.ROUTINES`, and `SYSIBM.SYSDUMMY1` from `varta-catalog` with RBAC + tenant isolation.

---

## 4. SQL PL & HADR vs VartaDB `raft-rs` Comparison

1. **SQL PL (Procedural Language):**
   - `CREATE PROCEDURE ... LANGUAGE SQL`, `DECLARE CONTINUE/EXIT HANDLER FOR SQLEXCEPTION/NOT FOUND`, `SIGNAL SQLSTATE`, `GET DIAGNOSTICS` compiled to `varta-script` PIR (see [VartaDB_Procedural_SQL_Architecture.md](VartaDB_Procedural_SQL_Architecture.md)).
2. **HADR vs VartaDB `raft-rs` Consensus:**

| Dimension | IBM Db2 HADR | VartaDB (`raft-rs` `M16-A` / `M16-B`) |
|---|---|---|
| **Replication Model** | Primary -> Standby log shipping (`SYNC`/`NEARSYNC`/`ASYNC`/`SUPERASYNC`). | Quorum-based Raft consensus (`raft-rs` sole backend; `OpenRaft` superseded). |
| **Split-Brain Protection** | Requires external TSA/Pacemaker quorum device. | Built-in Raft term + majority quorum fencing (no external cluster manager needed). |
| **Read Scaling** | `Reads on Standby` (ROS) with replay-window caveats. | Follower/lease-read semantics (`M16-B` + `M15` SSI). |
| **Security & Durability** | Optional native encryption. | Always-on AEAD (`VDBS` v2) + `spawn_blocking` `fsync` + mTLS 1.3 peer auth. |

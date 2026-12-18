# VartaDB — VARTA BRIDGE: Universal Compatibility Architecture

**Document ID:** `UCF-ARCH-001`  
**Decision Reference:** `OD-P3-W7-UCF-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED`  
**Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` (`Apache-2.0`) | Sole Consensus: `raft-rs`  

---

## 1. End-to-End Compilation & Execution Pipeline

VARTA BRIDGE routes every client protocol and query language through a single, dialect-aware, fail-closed pipeline:

```text
  Client Drivers (psql, psycopg2, pgx, mysql, JDBC, ODP.NET, ODBC, Db2 CLI, redis-cli)
         │
         ▼
  ┌───────────────────────────────────────────────────────────────────────────┐
  │ 1. Wire Protocol Layer (varta-pgwire-proto, varta-mysqlwire-proto,        │
  │    varta-orawire-proto, varta-tdswire-proto, varta-drdawire-proto,        │
  │    varta-cache-proto, varta-protocol HTTP/JSON)                           │
  └───────────────────────────────────────────────────────────────────────────┘
         │ SessionContext (DialectProfile, SemanticMode, Tenant, AuthToken)
         ▼
  ┌───────────────────────────────────────────────────────────────────────────┐
  │ 2. Dialect-Aware Parser & AST (varta-vql, varta-sql + DialectMode)        │
  │    - Lexical/syntax rules per dialect (quotes, bind vars, hints, DDL)     │
  │    - Bounded token/depth/byte limits (VL26-029)                           │
  └───────────────────────────────────────────────────────────────────────────┘
         │ DialectAst
         ▼
  ┌───────────────────────────────────────────────────────────────────────────┐
  │ 3. Typed Binder & Semantic Normalizer (varta-ir + varta-catalog)          │
  │    - Resolves objects, synonyms, types, NULL/empty-string, Temporal rules │
  │    - Enforces authorize_ir_and_acquire_tenant + RowFieldPolicy            │
  │    - Unsupported constructs -> ErrorCode::UnsupportedFeature (fail-closed)│
  └───────────────────────────────────────────────────────────────────────────┘
         │ Typed IrStatement / IrPlan (single canonical IR)
         ▼
  ┌───────────────────────────────────────────────────────────────────────────┐
  │ 4. Query Optimizer & Executor (varta-query) + Procedural VM (varta-script)│
  │    - SemanticMode-aware sort/NULL/aggregation + CTE/MERGE/CONNECT BY      │
  └───────────────────────────────────────────────────────────────────────────┘
         │
         ▼
  ┌───────────────────────────────────────────────────────────────────────────┐
  │ 5. Transaction, Storage & Consensus Core                                  │
  │    - varta-txn (MVCC / SSI M15, Savepoints, client_req_id dedup)          │
  │    - varta-storage (VDBS v2, WAL GroupCommitter, AEAD, HybridBlockCache)  │
  │    - varta-consensus (raft-rs M16-A / Multi-Raft M16-B / 2PC M16-C)       │
  └───────────────────────────────────────────────────────────────────────────┘
```

---

## 2. Existing 16-Component Audit & Gap Analysis

The following audit covers the 14 existing workspace crates in `Cargo.toml` plus the 2 Wave 4–7 protocol/adapter layers (`varta-engine-adapter` + wire/migration crates):

| # | Component / Crate | Current Role & Verified State | UCF Gap Analysis for Multi-Dialect Bridge |
|---|---|---|---|
| 1 | `varta-types` | Core `Value`, `FieldType`, `ErrorCode`, `Decimal`, `Date`, `Timestamp`. | Needs dialect-preserving temporal/numeric metadata (`TemporalSemantic`, `OracleDate`, `Decfloat` mapping, vendor error mapping). |
| 2 | `varta-catalog` | `Catalog`, `FieldDef`, `IndexDef`, `Catalog::version()`. | Needs `SynonymDef`, `SequenceDef`, `PackageDef`, `Dual` virtual relation, and multi-schema/owner namespace (`USER_`/`ALL_`/`DBA_`, `sys.*`, `SYSCAT.*`). |
| 3 | `varta-storage` | `VDBS` v2 segments, `WAL`, `GroupCommitter`, `HybridBlockCache`, AEAD. | **Zero format break allowed.** Must remain agnostic to dialect syntax; stores canonical `Value` payloads. |
| 4 | `varta-txn` | MVCC Snapshot Isolation, `collection_epochs`, native `SAVEPOINT` (Wave 7). | Needs `AUTONOMOUS_TRANSACTION` sub-txn isolation (Oracle), `XACT_ABORT` / implicit-txn mode (SQL Server), and `M15` SSI + `M16-B/C` distributed hooks. |
| 5 | `varta-vql` | VartaQL v0.4 parser & formatter (`VartaqlDialect::{V0_4, V0_2Legacy}`). | Stable; needs VartaScript procedural call/block integration (`EP03-C`). |
| 6 | `varta-sql` | SQL S1/S2 parser + `WITH` CTE + `ON CONFLICT` + `SAVEPOINT` (Wave 7). | Needs `SqlDialect::{Ansi, Postgres, MySql, Oracle19c, SqlServer, Db2}` lexer/parser modes (`""` vs `[]` vs `` `` ``, `:name` / `@p` / `?` binds, `MERGE`, `CONNECT BY`, `TOP`, `OUTPUT`). |
| 7 | `varta-ir` | Typed `IrStatement`, `IrQuery`, `SemanticMode`, `RelationKind`. | Needs `DialectProfile` (`NullEmptyStringPolicy`, `TemporalSemantics`, `CaseFolding`), `IrMerge`, `IrHierarchical` (`CONNECT BY`), `IrSequenceOp`, and `IrProcCall`. |
| 8 | `varta-query` | `PhysicalPlan`, `GroupAggregate`, `EncryptedSpillSorter`, `WithCtes`, `OnConflict`. | Needs `MERGE` executor, recursive/hierarchical `CONNECT BY` operator, `ROWNUM` / `TOP` / `FETCH FIRST`, and `OracleDate` arithmetic. |
| 9 | `varta-security` | `KeyHierarchy`, `TenantManager`, `RowFieldPolicy`, `ChainedAuditLog`, `VartaLicense` (W7). | Needs `SECURITY DEFINER` vs `SECURITY INVOKER` procedural token attenuation and dialect-specific auth verifiers (SCRAM-SHA-256, MySQL `caching_sha2_password`, Oracle `O5LOGON`, TDS/SSPI, DRDA `SECMEC`). |
| 10 | `varta-core` | `Engine`, `info_schema.rs` (`pg_catalog`), `contracts.rs`, `guarded_mutations.rs`. | Needs unified `SystemCatalogProvider` trait for `pg_catalog`, `information_schema`, Oracle `ALL_*/USER_*`, SQL Server `sys.*`, and Db2 `SYSCAT.*`. |
| 11 | `varta-protocol` | HTTP/JSON API (`QueryLanguage`, `language_version`, `CapabilitiesResponse`). | Needs `dialect` negotiation field (`oracle19c`, `tsql`, `db2luw`, etc.) in `/v1/capabilities` and `/v1/query`. |
| 12 | `varta-server` | Axum/Hyper HTTP server + TLS/mTLS + `/v1/cdc` + `/v1/metrics`. | Needs multi-listener port supervisor for wire-protocol frontends (`5432`, `3306`, `6379`, `1521`, `1433`, `50000`) with shared `Engine` & graceful drain. |
| 13 | `varta-client` | Rust client SDK (`connect_with_timeout`, `language_version`). | Needs dialect option passthrough for native Rust callers. |
| 14 | `varta-cli` | `vartadb shell`, `vartadb format`, `--language`. | Needs `--dialect` flag and `.dialect` REPL switcher for testing compatibility modes locally. |
| 15 | `varta-engine-adapter` + Wire Crates | `varta-pgwire-proto`, `varta-mysqlwire-proto`, `varta-cache-proto` (`experimental_sql` quarantined in W7). | `PG` needs `SQLAlchemy`/`GORM`/`libpq`/`JDBC` isolated CI fixes; `Oracle`/`TDS`/`DRDA` wire crates are `PROPOSED` (new). |
| 16 | `varta-script` (`EP03-B` PR #5) + `varta-migrate` | `varta-script` PIR VM (`IMPLEMENTED_NOT_RELEASED`); `varta-migrate` live PG->VartaDB (`QUALIFIED`). | `varta-script` needs `EP03-C` DB binding + procedural compiler targets (`PL/SQL`, `T-SQL`, `SQL PL` -> PIR); `varta-migrate` needs Oracle/SQLServer/Db2 extractors. |

---

## 3. Proposed Crate Dependency Graph (Acyclic, `#![forbid(unsafe_code)]`)

All new compatibility crates MUST preserve `validate_governance.py --ci` acyclic DAG rules and `ADR-0022` / `ADR-0026` boundaries (`varta-storage` and `varta-txn` never depend on `VartaLicense`, `varta-script`, or wire crates):

```text
  varta-types
     ├──► varta-catalog ──┐
     ├──► varta-security ─┼──► varta-ir ──► varta-query ──┐
     ├──► varta-storage ──┤                                ├──► varta-core
     ├──► varta-txn ──────┘                                │       ▲
     ├──► varta-vql / varta-sql (DialectMode) ─────────────┘       │
     └──► varta-script (depends ONLY on varta-types; ADR-0022)     │
                                                                   │
  Wire & Adapter Layer (depends on varta-core / varta-protocol):   │
     ├──► varta-pgwire-proto      (Community, Apache-2.0)          │
     ├──► varta-mysqlwire-proto   (Community, Apache-2.0)          │
     ├──► varta-cache-proto       (Community, Apache-2.0)          │
     ├──► varta-orawire-proto     (Enterprise-gated, PROPOSED) ────┤
     ├──► varta-tdswire-proto     (Enterprise-gated, PROPOSED) ────┤
     ├──► varta-drdawire-proto    (Enterprise-gated, PROPOSED) ────┤
     └──► varta-server / varta-cli / varta-migrate ────────────────┘
```

---

## 4. Temporal Type Architecture Amendment (Reopening `OD-EP03C-01`)

### 4.1 Background & Problem Statement
In Wave 6, **`OD-EP03C-01`** adopted Option A: keeping `varta_types::Value` unchanged (`VDBS` v2 compatibility) and normalizing `FieldType::Date` to midnight-UTC (`00:00:00.000Z`) at the `CompileBinder` / `ScriptHost` boundary.

However, under **VARTA BRIDGE**, **Oracle `DATE`** (unlike ISO/PostgreSQL/Native SQL `DATE`) stores **both calendar date AND time-of-day to 1-second precision** (`YYYY-MM-DD HH24:MI:SS`). Enforcing midnight-UTC truncation on Oracle `DATE` columns would **silently corrupt time-of-day data** in Oracle applications (`SYSDATE`, `CREATED_AT DATE`, `SYSTIMESTAMP` comparisons), violating VartaDB's core invariant against silent truncation. Conversely, allowing sub-day times in Native SQL / PostgreSQL `DATE` would violate calendar-date semantics.

### 4.2 Amendment Proposal (`OD-EP03C-01-A1`)
Reopen `OD-EP03C-01` for a targeted, **non-breaking** metadata + binder amendment:

1. **Preserve `VDBS` v2 On-Disk Format:** `varta_types::Value` and `VDBS` v2 segment encodings remain **100% unchanged** (`Value::Timestamp` stores UTC epoch milliseconds/nanoseconds). Zero migration of existing `v0.2.0-alpha.1` segments is required.
2. **Distinguish `FieldType::Date` vs `FieldType::OracleDate` (or `DateSemantics` Metadata) in `varta-catalog` & `varta-ir`:**
   - **Native SQL / PostgreSQL / MySQL / Db2 `DATE` (`DateSemantics::CalendarDate`):** Enforces strict midnight-UTC normalization (`00:00:00.000Z`) in `CompileBinder` and `varta-ir` (`OD-EP03C-01` Option A preserved). Non-midnight bindings fail closed (`ErrorCode::TypeMismatch`).
   - **Oracle `DATE` (`DateSemantics::DateTimeSeconds`):** Stored in `varta-catalog` with `DateSemantics::DateTimeSeconds` (or `FieldType::DateTimeSeconds`), mapped to `Value::Timestamp` at **1-second precision** (`subsec_millis == 0`), preserving `HH:MI:SS` without silent truncation and rejecting sub-second fractional parts fail-closed (or rounding only when explicitly `CAST` to `TIMESTAMP`).
3. **Wire & Formatter Round-Trip:**
   - `varta-orawire-proto` formats `DateTimeSeconds` as Oracle 7-byte binary `DATE` (`century, year, month, day, hour+1, min+1, sec+1`).
   - `varta-pgwire-proto` formats `CalendarDate` as `YYYY-MM-DD` (OID `1082`).
   - Cross-dialect `varta-script` (`EP03-C`) `CompileBinder` inspects `DateSemantics` on the target column/parameter so VartaScript never silently truncates an Oracle `DATE` or injects `HH:MI:SS` into a Native SQL `DATE`.

### 4.3 Evaluation & Gate
- **Security & Correctness:** Zero `VDBS` v2 format risk; zero silent time truncation; fail-closed on semantic mismatch.
- **Owner Action Required:** Explicit approval of **`OD-EP03C-01-A1`** in the Owner Decision Ledger before `W7-04` (`crates/varta-script/src/binder.rs`) finalizes `EP03-C` date binding.

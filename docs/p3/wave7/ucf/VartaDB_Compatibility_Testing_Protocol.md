# VartaDB — Universal Compatibility Testing & Differential Verification Protocol

**Document ID:** `UCF-TEST-001`  
**Decision Reference:** `OD-P3-W7-UCF-001`  
**Date:** `2026-12-18`  
**Status:** `PROPOSED`  
**Governance Alignment:** [VartaDB_Testing_Validation_Protocol.md](../../../VartaDB_Testing_Validation_Protocol.md) | `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS`  

---

## 1. Clean-Room & Legal Boundaries (`Apache-2.0` + `SQLC01` Separation)

1. **`Apache-2.0` Clean-Room Development:**
   - All wire-protocol crates (`varta-pgwire-proto`, `varta-mysqlwire-proto`, `varta-cache-proto`, `varta-orawire-proto`, `varta-tdswire-proto`, `varta-drdawire-proto`) and SQL dialect parsers are clean-room Rust implementations.
   - **Prohibited:** Copying GPL/AGPL server code, decompiling proprietary drivers (`oci.dll`, `db2jcc4`, `Microsoft.Data.SqlClient`), or redistributing proprietary client binaries inside VartaDB artifacts.
   - Reference engines used for differential testing (`PostgreSQL`, `MySQL 8.4`, `Oracle 19c XE/Free`, `SQL Server Developer`, `Db2 Community`) run strictly as **ephemeral CI/VartaLab comparison targets**, never linked into VartaDB binaries.
2. **Strict `SQLC01` Separation:**
   - `SQLC01 = UNRESOLVED_NORMATIVE_ACCESS` (lack of licensed ISO/IEC 9075 normative text) remains **`BLOCKED`**.
   - VARTA BRIDGE tests **vendor-documented behavior & real-driver interoperability**, and **NEVER** claims ISO/IEC 9075 SQL:2023 formal conformance under `SQLC08`.

---

## 2. Differential Testing Architecture (`VARF` & `VartaLab`)

Every dialect milestone (`C1`–`C6`) is qualified through **VartaDB Automated Replay & Fuzzing (`VARF`)** and **`VartaLab`** differential runners:

```text
  Synthetic Workload / SQLSmith-Dialect Corpus (100% synthetic, isolated tmpdir)
         │
         ├──────────────────────────► Reference Engine (PG / MySQL / Ora19c / MSSQL / Db2)
         │                                       │ (rows, types, SQLSTATE/vendor_err, order)
         ▼                                       ▼
  VartaDB Engine (DialectMode) ────► Differential Comparator (VARF)
         │                                       │
         └───────────────────────────────────────┴──► PASS / FAIL / KNOWN_DIVERGENCE
```

### Differential Comparison Rules
1. **Result-Set Parity:** Exact row count, column types, `NULL` vs `''` (per `DialectProfile`), numeric precision/scale, and temporal values (`DateSemantics::CalendarDate` vs `DateTimeSeconds`).
2. **Deterministic Ordering:** `ORDER BY` queries compare ordered sequences; unordered queries compare multisets (canonicalized).
3. **Fail-Closed Error Parity:** Unsupported features MUST return `UnsupportedFeature` / dialect error code (`ORA-*`, `Msg *`, `SQLSTATE`), **never** silent wrong results.
4. **Adversarial & Security Parity:** Every dialect suite includes:
   - Lexer/parser DoS fuzzing (byte/token/depth limits per `VL26-029`).
   - `RowFieldPolicy` masking & cross-tenant isolation checks (verifying catalog views `USER_*`/`sys.*`/`SYSCAT.*` never leak hidden columns or other tenants' schemas).
   - Crash/recovery & `SAVEPOINT` rollback parity.

---

## 3. Acceptance Gates Mapped to `L1` / `L2` / `L3`

| Gate Level | Required Checks for UCF Milestones |
|---|---|
| **`L1` (Per-PR / Workstream)** | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, unit + negative + regression tests, `#![forbid(unsafe_code)]`, `python3 scripts/validate_governance.py --ci`. |
| **`L2` (Milestone Gate)** | Real-driver integration suite (e.g., `psycopg2`/`pgx`/`SQLAlchemy`, `mysqlnd`, `python-oracledb` Thin, `pyodbc`/`SqlClient`, `ibm_db`) + `VARF` differential corpus >= threshold (`C4`: >= 90%, `C5`: >= 95%) + `ASan`/`UBSan` parity. |
| **`L3` (Phase / Release Gate)** | Full multi-OS CI + 60-min soak under dialect mix + `varta-migrate` live cutover checksum parity + `Independent Human Reviewer` sign-off (`NOT_RUN` items explicitly recorded, never masked as `PASS`). |

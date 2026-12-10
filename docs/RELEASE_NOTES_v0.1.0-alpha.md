# VartaDB `v0.1.0-alpha` Release Notes (Phase 2.5 Pre-Release)

> **Pre-Release Notice:** `v0.1.0-alpha` is an **early alpha pre-release** completing Phase 2.5 stabilization (`S01–S12` verified, Owner `GO` on `2026-12-10`). It is **not** production-ready and does not include Phase 3 (`P3A/P3B/P3C`, `M14–M21`, `EP01–EP06`, `TD01–TD07`, `AI01–AI05`) or financial-grade capabilities (`FMC01–FMC10`), which remain `PLANNED`. See [KNOWN_LIMITATIONS.md](KNOWN_LIMITATIONS.md) for current scope and constraints.

## Highlights

- **Core Transactional Engine (`varta-core`, `varta-txn`, `varta-storage`):**
  - MVCC Snapshot Isolation with first-committer-wins conflict detection and serialized collection mutation epochs (`S07`).
  - `DurabilityMode::Disk` with `XChaCha20-Poly1305` AEAD encryption, `GroupCommitter` WAL batching, `VDBS` v2 immutable segments, bounded `HybridBlockCache`, streaming compaction, checkpointing, encrypted backup, and PITR.
- **Dual Query Languages over Shared Typed IR (`varta-ir`, `varta-vql`, `varta-sql`, `varta-query`):**
  - **VartaQL v0.2-draft (`.vql`):** Ordered pipelines (`.take`, `.group`, `.aggregate`, `.join`, `.union`), Kleene 3-valued logic, `EncryptedSpillSorter`, and `L01–L21` conformance.
  - **SQL S1/S2 (`.sql`):** `CREATE TABLE`, `CREATE INDEX`, `INSERT`, `UPDATE`, `DELETE`, `SELECT`, `INNER JOIN`, `GROUP BY`/`COUNT`/`SUM`, `$1` positional binding.
- **P2 Safety Differentiators:**
  - **Typed Reusable Query Contracts (`S06`):** Immutable `(name, version)` definitions, optional vs. nullable validation, `IrEffect` checking, `L18` policy intersection, catalog invalidation, resource caps, SHA-256 audit fingerprinting, and `L21` fail-closed error handling.
  - **Guarded Mutations (`S07`):** `change` intents, redacted `preview`, separation-of-duties `approve`, atomic one-use execution with collection epoch validation (`L19`), and raw VartaQL/SQL bypass denial (`L20`).
- **Enterprise Security, Server, CLI, Rust Client & Standalone Connectors (`S05`, `S10`):**
  - TLS 1.3 `/v1` server, Argon2id auth, OIDC JWT, mTLS, `TenantManager`, `RowFieldPolicy`, `ChainedAuditLog`, `/v1/metrics`, `/v1/cdc`, and logical multi-database (`X-Varta-Database`).
  - Core Rust client (`varta-client`) and `vartadb` CLI with `--language vartaql|sql`.
  - Official SDKs, JDBC/ODBC drivers, BI, streaming, and orchestration connectors are published in the dedicated public repository: **[vartadb/VartaDB-Connector](https://github.com/vartadb/VartaDB-Connector)**.

## Verification Summary (`S01–S12`)

1. **`S08` Scale & 60m Soak (`PASS`):** 1,000,000 docs (`15.4x` cache RAM), 16-writer `GroupCommitter` (`2,045 ops/s`, `p99=10.86 ms`), 60-min mixed soak (`60/60` windows, `6` WAL checkpoint rotations, `peak_rss=89,040 KiB`, `0` errors), and exact WAL durability recovery (`docs/benchmarks/s08_raw_results.log`).
2. **`S01` Remote CI Matrix (`PASS`):** Multi-OS GitHub Actions matrix (`ubuntu-latest`, `macos-latest`, `windows-latest`), `cargo fmt`, `cargo clippy -- -D warnings`, `validate_governance.py --ci`, `cargo-deny`, and `cargo-audit`.
3. **`S12` Release Gate (`PASS`):** Reproducible `v0.1.0-alpha` CycloneDX SBOM (`vartadb-0.1.0-alpha-sbom.cdx.json`) & `SHA256SUMS` checksums generated via `scripts/package_alpha.py`, `validate_governance.py --phase-gate` passed, and owner `GO` sign-off recorded on `2026-12-10`.

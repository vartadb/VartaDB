# VartaDB `v0.1.0-alpha` Release Notes (Draft — Phase 2.5)

> **Status:** Draft ready for `S12` independent review (`S01` remote CI & `S08` 1M-doc / 60-min soak passed on commit `99687d8b40`). Do not tag, merge to `main`, or publish without explicit owner authorization.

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
- **Enterprise Security, Server, CLI & SDKs (`S05`, `S10`):**
  - TLS 1.3 `/v1` server, Argon2id auth, OIDC JWT, mTLS, `TenantManager`, `RowFieldPolicy`, `ChainedAuditLog`, `/v1/metrics`, `/v1/cdc`.
  - Rust (`varta-client`), Python (`sdks/python`), TypeScript (`sdks/typescript`) SDKs, and `vartadb` CLI with `--language vartaql|sql`.

## Verification & Remaining Gate Before Release Tagging

1. **`S08` Scale & 60m Soak (`PASS`):** 1,000,000 docs (`15.4x` cache RAM), 16-writer `GroupCommitter` (`2,045 ops/s`, `p99=10.86 ms`), 60-min mixed soak (`60/60` windows, `6` WAL checkpoint rotations, `peak_rss=89,040 KiB`, `0` errors), and exact WAL durability recovery (`docs/benchmarks/s08_raw_results.log`).
2. **`S01` Remote CI Matrix (`PASS`):** GitHub Actions run `48473615185` on commit `99687d8b40adfa0a08a862c1a331e69d3f7e714b` (`ubuntu-latest`, `macos-latest`, `windows-latest`, `fmt`, `clippy`, `validate_governance.py --ci`, `cargo-deny`, `cargo-audit`, TypeScript `tsc`).
3. **Remaining (`S12`):** Independent human security/code review and explicit owner `GO` sign-off before tagging `v0.1.0-alpha`.

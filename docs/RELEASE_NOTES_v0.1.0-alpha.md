# VartaDB `v0.1.0-alpha` Release Notes (Draft — Phase 2.5)

> **Status:** Draft awaiting completion of `S08` (1M-doc / 60-min soak), remote multi-OS CI (`S01`), and owner release approval (`S12`). Do not tag or publish without owner authorization.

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

## Known Remaining Gates Before Release Tagging

1. Full `S08` 1M-document benchmark and 60-minute mixed soak test.
2. Remote GitHub Actions matrix (`ubuntu-latest`, `windows-latest`, `macos-latest`), `cargo-deny`, `cargo-audit`, and TypeScript `tsc` verification.
3. Independent human security/code review and owner sign-off.

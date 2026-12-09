<p align="center">
  <img src="docs/assets/vartadb-logo.jpg" alt="VartaDB Logo" width="420" />
</p>

# VartaDB

VartaDB is an original, secure-by-default, async-first, portable database engine written in Rust, combining transactional reliability (MVCC snapshot isolation, WAL, at-rest encryption) with document/KV developer simplicity, the **VartaQL** (`.vql`) query pipeline language, and **SQL S1/S2** (`.sql`) compatibility over a shared typed IR.

> **Status:** **Phase 2.5 — Stabilization and PRD Alignment (`S01–S07, S09–S11`)** — Includes shared typed IR (`varta-ir`), VartaQL v0.2-draft & SQL S1/S2 (`varta-sql`), wired `VDBS` v2 segments, `HybridBlockCache`, `GroupCommitter`, enterprise security (`TenantManager`, `OidcVerifier`, `RowFieldPolicy`, `ChainedAuditLog`), typed query contracts (`S06`), guarded mutations (`S07`), `/v1/metrics`, and Rust/Python/TypeScript SDKs + `vartadb` CLI (`--language vartaql|sql`). See [docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md) and [docs/STATUS.md](docs/STATUS.md).

## Documentation

- Feature List, Capability & Specifications: [docs/FEATURES_AND_SPECIFICATIONS.md](docs/FEATURES_AND_SPECIFICATIONS.md)
- Quickstart Tutorial (< 15 min): [docs/tutorial.md](docs/tutorial.md)
- Operator Runbook: [docs/runbook.md](docs/runbook.md)
- Known Limitations: [docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md)
- Product & Engineering Specification (PRD v1.3): [docs/plan/VartaDB_PRD.md](docs/plan/VartaDB_PRD.md)
- VartaQL Language Specification (v0.2-draft): [docs/plan/VartaQL_Language_Specification.md](docs/plan/VartaQL_Language_Specification.md)
- Testing & Validation Protocol: [VartaDB_Testing_Validation_Protocol.md](VartaDB_Testing_Validation_Protocol.md)
- Implementation Plan & Backlog: [docs/IMPLEMENTATION_PLAN.md](docs/IMPLEMENTATION_PLAN.md)
- Current Status & Verification Baseline: [docs/STATUS.md](docs/STATUS.md)
- Requirement-to-Test Matrix: [docs/TEST_MATRIX.md](docs/TEST_MATRIX.md)
- Architecture Decision Records: [docs/adr/](docs/adr/)
- Specification Fixtures: [docs/spec/](docs/spec/)
- Agent Governance: [AGENTS.md](AGENTS.md)

## Workspace Layout

- `crates/varta-types` — Domain values, IDs, limits, and stable error codes
- `crates/varta-catalog` — Collection metadata, optional schemas, and index definitions
- `crates/varta-storage` — Memory engine, WAL, segments, manifest, and recovery
- `crates/varta-txn` — MVCC snapshots, conflict detection, and commit coordinator
- `crates/varta-vql` — VartaQL lexer, parser, AST, and validation
- `crates/varta-ir` — Shared typed IR, Kleene 3-valued logic, and semantic binder
- `crates/varta-sql` — SQL S1/S2 parser and lowering to `varta-ir`
- `crates/varta-query` — Binder, planner, and bounded executor
- `crates/varta-security` — Auth, RBAC, Argon2id, AEAD integration, and audit logging
- `crates/varta-core` — Embedded `Engine` / `Session` / `Transaction` facade
- `crates/varta-protocol` — Versioned transport DTOs and canonical JSON codecs
- `crates/varta-server` — TLS 1.3 HTTP JSON server (`/v1`)
- `crates/varta-client` — Asynchronous Rust client SDK
- `crates/varta-cli` — `vartadb` CLI executable

## Maintainer

- **[@danielhendrawan](https://github.com/danielhendrawan)**

## License

- **Core Engine, CLI & Official SDKs:** Licensed under the [Apache License, Version 2.0](LICENSE) (see also [NOTICE](NOTICE)).
- **Enterprise & Managed Cloud Offerings:** Commercial modules and enterprise support are licensed separately under a Commercial License.

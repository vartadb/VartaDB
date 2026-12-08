<p align="center">
  <img src="docs/assets/vartadb-logo.jpg" alt="VartaDB Logo" width="420" />
</p>

# VartaDB

VartaDB is an original, secure-by-default, async-first, portable database engine written in Rust, combining transactional reliability (MVCC snapshot isolation, WAL, at-rest encryption) with document/KV developer simplicity and the **VQL** (`.vql`) query pipeline language.

> **Status:** **Phase 2 Production Candidate (`M0–M13`)** — Includes `VDBS` v2 segments, bounded hybrid block cache, WAL group commit, `Decimal`/`Timestamp`, unique/composite indexes, VQL `join`/`group_by`/`agg`/`union` with encrypted spill-to-disk, durable `request_id` idempotency, PITR & CDC, enterprise security (`ADR-0007`), `/v1/metrics`, and Rust/Python/TypeScript SDKs. See [docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md).

## Documentation

- Feature List, Capability & Specifications: [docs/FEATURES_AND_SPECIFICATIONS.md](docs/FEATURES_AND_SPECIFICATIONS.md)
- Quickstart Tutorial (< 15 min): [docs/tutorial.md](docs/tutorial.md)
- Operator Runbook: [docs/runbook.md](docs/runbook.md)
- Known Limitations: [docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md)
- Product & Engineering Specification: [VartaDB_PRD.md](VartaDB_PRD.md)
- Implementation Plan & Backlog: [docs/IMPLEMENTATION_PLAN.md](docs/IMPLEMENTATION_PLAN.md)
- Current Status & Verification Baseline: [docs/STATUS.md](docs/STATUS.md)
- Architecture Decision Records: [docs/adr/](docs/adr/)
- Specification Fixtures: [docs/spec/](docs/spec/)
- Agent Governance: [AGENTS.md](AGENTS.md)

## Workspace Layout

- `crates/varta-types` — Domain values, IDs, limits, and stable error codes
- `crates/varta-catalog` — Collection metadata, optional schemas, and index definitions
- `crates/varta-storage` — Memory engine, WAL, segments, manifest, and recovery
- `crates/varta-txn` — MVCC snapshots, conflict detection, and commit coordinator
- `crates/varta-vql` — VQL lexer, parser, AST, and validation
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

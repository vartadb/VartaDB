# Track C — Single-Engine Integration Contract

**Document ID:** `WAVE3-TRACK-C-001`  
**Status:** `CONTRACT_COMPLETE` (`GO`)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev` | `#![forbid(unsafe_code)]`

---

## 1. Core Architectural Invariant: One Engine, One Binder, One Policy Choke Point

All data-plane frontends — native (`varta-vql`, `varta-sql`, `varta-server` HTTP/JSON, `varta-client`), procedural (`varta-script` `EP03-C/D`), and planned compatibility adapters (`varta-pgwire` `M17`, `varta-mysqlwire`, `varta-migrate`) — **MUST** converge on:
1. **Single Semantic Binder (`varta-ir`):** Every query and mutation lowers to typed `IrQuery` / `IrStatement` with Kleene 3-valued logic, explicit type checks, and zero silent clause dropping.
2. **Single Composition Root (`varta-core`):** Every execution enters through `authorize_ir_and_acquire_tenant`, enforcing:
   - `varta-security` RBAC (`SEC-03`), `RowFieldPolicy` (`VQL11` non-enumerating `Forbidden("access denied")`), and `S07` guarded mutations.
   - `ExecutionLimits` (memory, rows, recursion, fuel, wall-clock deadline, `CancelToken::check()`).
   - `ChainedAuditLog` (`ADR-0016` fail-closed) and `CdcStore` (`ADR-0017` committed-only `main` branch events).
3. **Single Transaction & Storage Engine (`varta-txn` + `varta-storage`):** MVCC, `M15` SSI (`SQLSTATE 40001`), `M14` CoW branches, `VDBS` v2 + WAL `GroupCommitter` (`fsync`), and `XChaCha20-Poly1305` AEAD.

---

## 2. Frontend-to-Engine Boundary Contracts

| Frontend / Adapter | Allowed Crate Dependencies | Forbidden Bypasses | Required Error Mapping |
|---|---|---|---|
| `varta-vql` (v0.4) | `varta-types`, `varta-ir` | Direct `varta-storage` / `varta-txn` access | `VartaError` (`InvalidQuery`, `UnsupportedFeature`) |
| `varta-sql` (S1/S2 + `SQLC08`) | `varta-types`, `varta-ir` | Unfiltered bulk DML; silent clause drops | `VartaError` + `SQLSTATE` (`SQLC05`) |
| `varta-script` (`EP03-C/D`) | `varta-types` only (`CompileBinder` / `ScriptHost` traits) | String interpolation in SQL/VQL; `SECURITY DEFINER` in V1; WAL replay re-execution | Noncatchable `ResourceLimit`, `40001`, `Forbidden`, `ConstraintViolation` |
| `varta-pgwire` (`M17` planned) | `varta-core`, `varta-types`, `varta-security` | Direct catalog/storage reads; bypassing `SCRAM-SHA-256`/TLS | `SQLSTATE` (`40001`, `23505`, `42501`, `0A000`, `57014`) |
| `varta-mysqlwire` (Track G planned) | `varta-core`, `varta-types`, `varta-security` | Direct storage access; silently ignoring `LOCK TABLES` | MySQL `1213`/`40001`, `1235` (`ER_NOT_SUPPORTED_YET`) |
| `varta-cache` (Track H planned) | `varta-types`, `varta-security` (auth/TLS only) | **ZERO** coupling to `varta-storage`, `varta-txn`, or `varta-wal` | `-OOM` / `-ERR` (`RESP2`/`RESP3`) |
| `varta-migrate` (Track I planned) | `varta-client` / `varta-core` | Any write (`INSERT`/`UPDATE`/`DELETE`/`DDL`) on source DB | Checksum/type fail-closed; resumable checkpoint |

---

## 3. Concurrency, Async & Durability Contracts

1. **Tokio Reactor Protection:** Never hold synchronous locks (`std::sync::Mutex`, `RwLock`) across `.await`; offload blocking WAL `fsync`, KMS/HSM calls, and `EncryptedSpillSorter` disk I/O to bounded `spawn_blocking` pools.
2. **Consensus Ordering (`raft-rs`):** `entries()`, `hs()`, and `snapshot()` **MUST** be `fsync`ed before `RawNode::advance(ready)` and before dispatching `persisted_messages()`.
3. **Enterprise Isolation:** `varta-storage` and `varta-txn` **NEVER** import `VartaLicense` or alter on-disk formats by edition.

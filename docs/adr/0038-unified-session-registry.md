# ADR-0038 — Unified Cross-Protocol `SessionRegistry` Foundation

- **Status:** Foundation slice implemented on isolated branch `p3/wave68-session-registry-adr0038` (branched from Track A `b1f7be93ac2220e26484b3f212706d4c0a0330eb` / `ADR-0037`; **NOT** integrated into RC7; pending Owner review)
- **Date:** 2026-12-26
- **Directive:** Wave 68 Queued Workstream Q4 (`ADR-0038`)
- **Capability Status:** **`sessions_management = UNSUPPORTED`** (remains honestly `UNSUPPORTED` / `501 Not Implemented` / SQLSTATE `0A000` until HTTP, PGWire, `SecurityManager`, and Studio Phase 6 E2E wiring lands and passes L1–L3 gates)
- **ADR Numbering Reconciliation:**
  - `ADR-0028` is G4 Atomic WAL Payload Fingerprints (`0028-g4-atomic-wal-payload-fingerprints.md`).
  - `0033..0035` are reserved by PR #33.
  - `ADR-0036` is Security-Preserving Fail-Closed PITR (`0036-security-preserving-pitr.md`).
  - `ADR-0037` is PGWire `CancelRegistry` CSPRNG Secrets, Constant-Time Comparison, Bounded Capacity & RAII Lifecycle (`0037-pgwire-cancel-csprng-and-raii-lifecycle.md`).
  - Wave 67's draft `WAVE67_UNIFIED_SESSION_REGISTRY_DESIGN.md` carried a stale `ADR-0028 (DRAFT)` label; **`ADR-0038`** is the canonical ADR number for the Unified Cross-Protocol `SessionRegistry`.

## Context

VartaDB serves queries across HTTP `/v1` (`varta-server`), PGWire v3 (`varta-pgwire-proto`), an isolated Track G MySQLWire v10 prototype (`varta-mysqlwire-proto`), and engine/adapter bridge callers (`varta-engine-adapter`). While `ActiveQueryRegistry` tracks in-flight queries and `ADR-0037` hardened PGWire's `CancelRegistry` with OS CSPRNG secrets, constant-time comparison, bounded capacity, and RAII unregistration, VartaDB still lacks a unified, protocol-agnostic session registry providing:

1. Unpredictable, generation-fenced opaque `SessionId` identity across `Http`, `PgWire`, `MysqlWire`, and `Bridge`.
2. Bounded global, per-tenant, and per-protocol session capacity with fail-closed `ResourceLimit` (`pg_sqlstate = "53300"`) admission control.
3. Strict secret-redacted `SessionMetadata` (structurally incapable of holding raw passwords, bearer tokens, cancel secrets, cookies, or bound parameters; SQL/VartaQL query previews redacted before storage; control characters stripped from labels).
4. Tenant-scoped admin session enumeration and non-disclosing cross-tenant termination (`NotFound`, eliminating existence oracles).
5. Cooperative cancellation delegating directly to the existing `varta_query::CancelToken` and `ActiveQueryRegistry` without duplicating cancellation subsystems or holding mutexes across `.await`.
6. Generation-fenced synchronous RAII cleanup (`SessionGuard::drop`) and graceful shutdown draining (`drain_all()`).

## Decision

Implement the minimal, `#![forbid(unsafe_code)]`, zero-new-dependency (`Cargo.lock` byte-identical) foundation slice in `crates/varta-core/src/session_registry.rs`, exported from `varta_core`:

1. **Unpredictable, Generation-Fenced `SessionId`:**
   - Wire format: `sess_<slot:016x>_<generation:016x>_<nonce:016x>` (55 lowercase ASCII bytes).
   - `slot` and `generation` are strictly monotonic non-zero `u64` counters (no slot reuse within a process lifetime; checked arithmetic fails closed on overflow).
   - `nonce` is a non-zero 64-bit random tag generated exclusively via `varta_security::try_fill_os_random` outside the registry lock (bounded retry up to 64 attempts on zero draw; fails closed on OS CSPRNG error — zero deterministic fallback).
   - `SessionId` nonce comparison uses constant-time XOR folding (`std::hint::black_box`), including dummy comparison when `slot` is absent, avoiding short-circuit branching.
   - `SessionId::parse_opaque` strictly rejects malformed lengths, non-ASCII bytes, control characters, path separators, uppercase hex, or zero fields.

2. **Protocol Coverage (`SessionProtocol`):**
   - Variants: `Http`, `PgWire`, `MysqlWire`, and `Bridge`.
   - `varta-mysqlwire-proto` remains an isolated prototype and is not wired into `varta-cli` or `varta-server`.

3. **Secret-Redacted `SessionMetadata`:**
   - Structurally excludes passwords, password hashes, bearer tokens, PGWire cancel secrets, MySQL handshake nonces, cookies, CSRF tokens, TLS keys/certs, and bound parameter maps.
   - Control characters (`< 0x20`, `0x7F`) are stripped from `application_name` and `peer_addr_redacted`; `tenant_id`, `username`, `database`, and `auth_method` reject empty/control-character values on registration.
   - Query previews passed to `SessionGuard::set_active_query` are redacted **before** acquiring the registry lock via `redact_query_preview` (bounded 64 KiB scan, strips `--` / `//` / nested `/* ... */` comments, replaces `'...'`, `E'...'`, `X'...'`, `B'...'`, `N'...'`, `$$...$$`, `$tag$...$tag$`, `"..."`, hex/bin/octal, and numeric literals with `$N`, fail-closed on unclosed quotes/comments, UTF-8 char-boundary truncation).
   - Custom `Debug` implementations and `SessionMetadata::to_json_value()` emit strictly allowlisted redacted fields.
   - Follow-up wiring (Slice 3) should consolidate `redact_query_preview` with `varta-server/src/query_stats.rs::normalize_and_redact_query` into a single shared `varta-core::query_redact` module.

4. **Bounded Capacity & Synchronous RAII `SessionGuard`:**
   - `SessionRegistryConfig` enforces `max_total_sessions` (default `1024`), `max_sessions_per_tenant` (default `256`), and `max_sessions_per_protocol` (default `768`), plus `max_preview_chars` (default `256`, hard cap `512`).
   - Excess registrations or registrations after `drain_all()` fail closed with `VartaError { code: ErrorCode::ResourceLimit, pg_sqlstate: Some("53300"), .. }`.
   - `SessionGuard` holds a synchronous reference to the registry mutex (never held across `.await`). `Drop` matches both `generation` and constant-time `nonce` before removing the entry and decrementing `tenant_counts` (removing zeroed keys) and `protocol_counts` (removing zeroed keys), so a stale guard can never evict a newer registration.
   - Internal invariant: `entries.len() == tenant_counts.values().sum() == protocol_counts.values().sum()`.

5. **Tenant-Scoped Authorization & Non-Disclosing Termination:**
   - `list_sessions(caller_ctx)` requires `caller_ctx.is_admin == true` (non-admin fails closed with `ErrorCode::Forbidden`) and returns strictly sessions matching `caller_ctx.tenant_id` (and optional `caller_ctx.database`). `list_own_sessions(caller_ctx)` exposes strictly a caller's own sessions within their tenant.
   - `terminate_session(caller_ctx, target_id, reason)` (and `terminate_session_fenced` with optional `expected_generation`):
     - Unknown `slot`, mismatched `nonce`, or **cross-tenant target (even for another tenant's admin)** all return identical `ErrorCode::NotFound` (`"session not found"`), eliminating cross-tenant existence oracles.
     - Same-tenant non-admin targeting another user returns `ErrorCode::Forbidden`.
     - Same-tenant `expected_generation` mismatch returns `ErrorCode::Conflict`.
     - Repeat terminate on an already-terminating session returns `Ok(TerminateSessionOutcome::AlreadyTerminating { .. })` idempotently.
     - State transitions out of `TerminateRequested` / `Draining` / `Closed` back to active states are rejected monotonically.

6. **Zero Duplicate Cancellation & Lock-Free Hook Dispatch:**
   - Uses a single synchronous `std::sync::Mutex<RegistryState>` and stores zero strong `Arc<EngineInner>` references.
   - `terminate_session` and `drain_all` snapshot cancellation targets (`CancelToken`, optional `ActiveQueryRegistry` query ID, optional `SessionTerminationHook`), **release the `SessionRegistry` mutex**, and only then invoke `CancelToken::cancel()`, `ActiveQueryRegistry::cancel_query(...)`, and `SessionTerminationHook::on_terminate(reason)`.
   - `drain_all()` marks the registry draining (rejecting new admissions with `53300`), transitions live sessions to `TerminateRequested` (`TerminationReason::ServerShutdown`), cancels attached tokens/queries, and fires hooks while keeping entries observable until their owners' `SessionGuard` drops.

7. **Strict Lock Order (for upcoming HTTP/PGWire/Engine integration):**
   1. Listener `draining` atomic flag (`Release`/`Acquire`)
   2. `SessionRegistry` mutex (copy targets, drop immediately)
   3. `ActiveQueryRegistry` mutex (copy/mark cancel, drop immediately)
   4. `EngineInner.managed_txns` mutex (extract `ManagedTxn`, drop immediately, then rollback)
   5. `SecurityManager` mutex (revoke token digest, drop immediately)
   6. `ChainedAuditLog` mutex (append allow/deny audit entry)

## Non-Goals (Deferred to Subsequent Waves / Studio Phase 6)

- Flipping `sessions_management` from `"UNSUPPORTED"` / `false` (remains **strictly `UNSUPPORTED`**).
- Wiring HTTP `/v1/admin/sessions` and `/v1/admin/sessions/{id}/terminate`, `SecurityManager` token-digest revocation / `disable_user` / `rotate_password`, `ManagedTxn` `session_id` tagging, `varta-engine-adapter` / `varta-pgwire-proto` `FATAL 57P01` + idle/max-lifetime timers, or Studio Phase 6 BFF/UI routes.
- Sharing `varta-core::query_redact` between `varta-server/src/query_stats.rs` and `session_registry.rs`.
- Cross-node distributed session registries (`FMC01–FMC10`).
- Promoting `varta-mysqlwire-proto` beyond isolated experimental prototype status.

## Consequences

- **Positive:** Single `#![forbid(unsafe_code)]`, bounded, CSPRNG-fenced, secret-redacted foundation in `varta-core` with zero new dependencies and zero duplicate cancellation mechanisms, ready for Studio Phase 6 / Slice 2–6 integration.
- **Negative / Cost:** HTTP `/v1`, PGWire, `SecurityManager`, `ManagedTxn`, and Studio BFF/UI wiring remain follow-up slices; until all 9 cutover gates in `WAVE67_UNIFIED_SESSION_REGISTRY_DESIGN.md` pass and the Owner approves, `sessions_management` must remain `"UNSUPPORTED"`.
- **Protocol Relationship with `ADR-0037`:** `ADR-0037` remains the active defense for PGWire's unauthenticated 32-bit `CancelRequest` bearer token. When PGWire adopts `SessionRegistry`, `SessionGuard` will own the session lifecycle alongside `CancelGuard` (and CSPRNG cancel secrets remain mandatory).

## Verification

Unit, negative, security, and concurrency tests inside `crates/varta-core/src/session_registry.rs` (`SR-NEG-*`) verify:
- Unpredictable non-zero `SessionId` generation, monotonic `generation`, strict `parse_opaque` validation, and OS-RNG failure / zero-retry fail-closed handling.
- Bounded total, per-tenant, and per-protocol capacity (`ResourceLimit`, `pg_sqlstate = "53300"`) and post-`drain_all()` admission rejection.
- Secret redaction in custom `Debug`, `to_json_value()` serialized snapshots, SQL/VartaQL literals, unclosed strings/comments, and control-character-injected labels.
- Cross-tenant enumerate & terminate non-disclosure (`NotFound`), non-admin enumerate/terminate rejection (`Forbidden`), unknown session handling (`NotFound`), optimistic generation conflict (`Conflict`), and self-termination authorization.
- Monotonic state transitions, RAII `Drop` cleanup (including panic unwind and zeroed counter map pruning), and stale-guard fencing.
- Cooperative `CancelToken`, `ActiveQueryRegistry::cancel_query`, and `SessionTerminationHook` invocation outside the registry lock (plus `drain_all()` shutdown behavior).
- Concurrent multi-thread register / list / terminate / drop race preserving exact counter invariants with zero deadlocks or panics.

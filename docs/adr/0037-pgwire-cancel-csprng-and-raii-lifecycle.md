# ADR-0037 — PGWire `CancelRegistry` CSPRNG Secrets, Constant-Time Comparison, Bounded Capacity & RAII Lifecycle

- **Status:** Implemented on isolated branch `p3/wave68-b05-pgwire-cancel-security` (branched from frozen RC6 `fb89284d6d157d092d0cbc557509cb2c39b98eb7`; pending Owner review and release-candidate decision)
- **Date:** 2026-12-26
- **Directive:** Wave 68 Track A — P0 Security Closure (`B-05`)
- **ADR Numbering Reconciliation:** `ADR-0028` is G4 Atomic WAL Payload Fingerprints (`0028-g4-atomic-wal-payload-fingerprints.md`); `0033..0035` are reserved by PR #33; `ADR-0036` is Security-Preserving Fail-Closed PITR (`0036-security-preserving-pitr.md`). Wave 67's draft `Unified SessionRegistry` document used a stale `ADR-0028 (DRAFT)` label; **`ADR-0038` is reserved for future Unified Cross-Protocol `SessionRegistry`**.

## Context

Direct inspection of frozen RC6 (`fb89284d6d157d092d0cbc557509cb2c39b98eb7`) confirmed security defect `B-05` in `varta-pgwire-proto` (which **IS** wired into the shipped `vartadb serve` binary behind the opt-in loopback-only flag `--pgwire-bind`, NOT `--enable-pgwire`):

1. **Deterministic cancel secret:** `CancelRegistry::register` (`crates/varta-pgwire-proto/src/server.rs:53`) generated `secret = pid.wrapping_mul(31337) ^ 0x5A5A_1234` using a predictable sequential `AtomicI32` starting at `1000`. Any caller who could connect to the loopback PGWire port (or guess/observe active `pid`s) could compute valid cancel tokens and send unauthenticated `CancelRequest` (`80877102`) packets to cancel arbitrary queries across sessions/tenants (note: `SSLRequest` is `80877103`, `CancelRequest` is `80877102`).
2. **Non-constant-time map lookup & dual-lock race:** `sessions: tokio::sync::Mutex<HashMap<(i32, i32), Arc<AtomicBool>>>` and `active_handles: std::sync::Mutex<HashMap<(i32, i32), CancelHandle>>` keyed entries by `(pid, secret)` across two separate locks. Hash equality on `(pid, secret)` did not provide constant-time secret comparison, and `cancel()` / `set_active_handle()` / `unregister()` could race across the two locks.
3. **Non-RAII unregistration:** `serve_connection` and `handle_pg_engine_conn` called `cancels.unregister(pid, secret).await` explicitly on normal exit and read errors only; early `?` returns on write errors, task panics, or Tokio task aborts (`JoinSet::abort_all()` during shutdown deadline expiry) leaked entries indefinitely.
4. **Unbounded registry capacity:** `HashMap` grew without limit, allowing connection floods or leaks to exhaust memory.
5. **No `pid` collision check on wraparound:** Sequential `AtomicI32::fetch_add` did not guard against `0`/negative values or active `pid` collision on wraparound.

Simultaneous audit of `varta-mysqlwire-proto` confirmed it is **NOT** imported, built into, or launched from `varta-cli` or `varta-server` (remains an isolated Track G experimental prototype). It lacks kill authorization (`COM_PROCESS_KILL` `0x0C`, `KILL QUERY`, `KILL`), uses hardcoded handshake nonces (`b"varta-sha2-nonce-001"` / `b"varta-proto-nonce-00"`), lacks graceful shutdown draining, and must remain disabled until full authorization and cryptographic hardening pass.

## Decision

Keep this fix strictly minimal and isolated (do **NOT** implement the full Unified `SessionRegistry`, reserved for `ADR-0038`), with **zero `Cargo.lock` changes** and `#![forbid(unsafe_code)]`:

1. **OS CSPRNG Helper (`varta-security` → `varta-engine-adapter` → `varta-pgwire-proto`):**
   - Expose `varta_security::try_fill_os_random(buf: &mut [u8]) -> Result<()>` backed by existing `rand::rngs::OsRng::try_fill_bytes` (`Cargo.lock` byte-identical).
   - Re-export via `varta-engine-adapter`.
   - Fail closed (`PgWireError::Internal`) if the OS CSPRNG returns an error; never fall back to a deterministic or non-cryptographic PRNG.
2. **Unpredictable Collision-Checked `pid` & Non-Zero CSPRNG `secret`:**
   - Draw 8 random bytes per registration outside the registry lock: `pid` is masked to positive `i32` (`1..=i32::MAX`), `secret` is full non-zero 32-bit `i32`.
   - Skip `pid <= 0`, `secret == 0`, or any `pid` currently active in `sessions` with a bounded retry limit (`64` attempts); fail closed without overwriting existing entries if exhausted.
3. **Single Synchronous `std::sync::Mutex` + Constant-Time Comparison:**
   - Replace the dual `tokio::sync::Mutex` + `std::sync::Mutex` maps with one `std::sync::Mutex<CancelState>` keyed by `pid: i32`. Never hold a lock across `.await`, flag updates, or `CancelHandle::cancel()`.
   - Compare secrets with `constant_time_eq_i32` (XOR-fold loop with `std::hint::black_box`), including a dummy comparison when `pid` is absent, and combine `(exists & secret_ok)` without short-circuit branching to reduce timing side channels.
   - Return uniform silent EOF on `CancelRequest` regardless of match/mismatch per PostgreSQL v3 protocol.
   - Redact `secret` as `"[REDACTED]"` in `Debug` implementations of `CancelEntry`, `CancelGuard`, and `CancelRegistry`.
4. **Generation-Tagged RAII `CancelGuard`:**
   - `CancelRegistry::register(self: &Arc<Self>) -> Result<CancelGuard, PgWireError>` returns a `CancelGuard` holding `(pid, generation, secret)`.
   - `Drop` synchronously unregisters the entry (even on write error `?`, task panic unwind, or Tokio `abort()`).
   - Removal and `ActiveCancelGuard` handle updates match both monotonic `generation: u64` and constant-time `secret`, ensuring a stale guard drop can never remove or clear a re-registered session even if `(pid, secret)` were ever reused.
5. **Bounded Registry Capacity & Graceful Shutdown Drain:**
   - Default cap `DEFAULT_MAX_CANCEL_ENTRIES = 1024` (configurable via `CancelRegistry::with_capacity`), checked both before drawing OS entropy and under the lock before insert.
   - Excess connections fail closed cleanly with PostgreSQL `FATAL` `53300` (`too many connections`) and immediately call `session.logout()` in `engine_bridge.rs` to avoid leaking adapter sessions.
   - `spawn_bound_loopback_server_with_adapter_graceful` invokes `cancels.clear()` after joining/aborting all connection tasks so shutdown deterministically drains/clears the registry.

## Protocol & Residual Risk Note

- **PGWire v3 32-bit `CancelRequest` bearer capability:** Per the PostgreSQL v3 wire protocol specification, `CancelRequest` carries only a 32-bit `pid` and 32-bit `secret` on a separate unauthenticated socket. While CSPRNG generation eliminates deterministic forgery, passive eavesdropping over plaintext or high-rate brute force (~`2^31` attempts) remains a protocol-level limit. Loopback-only binding, TLS in networked deployments, and connection/rate limits remain mandatory defense-in-depth.
- **`varta-mysqlwire-proto`:** Remains experimental and unreferenced by `varta-cli`/`varta-server`.
- **`Unified SessionRegistry` (`ADR-0038`):** Cross-protocol session enumeration/management and unified cancellation remain deferred to a separate ADR and implementation PR.

## Verification

Targeted unit, negative, concurrency, and `engine_bridge` integration tests cover:
- CSPRNG secret entropy, non-zero & positive `pid`, non-match against legacy formula, and `Debug` secret redaction.
- Failing OS CSPRNG fail-closed behavior.
- `pid = 0`, negative `pid`, `secret = 0`, and `i32::MAX` wraparound collision retry + exhaustion fail-closed.
- Invalid secret, legacy formula, unknown `pid`, and cross-session/cross-tenant cancel rejection with silent EOF.
- Deterministic RAII `Drop` cleanup on normal exit, stale guard drop (identical `(pid, secret)` re-registration), task panic unwind, and Tokio task `abort()`.
- Bounded capacity rejection (`CapacityExceeded` unit test + TCP `53300` without session leak).
- Concurrent register/cancel/double-cancel/unregister stress race and `clear()` shutdown drain.
- Graceful `engine_bridge` shutdown draining `CancelRegistry` to empty.

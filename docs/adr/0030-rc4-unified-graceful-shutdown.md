# ADR-0030 — Unified Graceful Shutdown (`SIGINT` + Unix `SIGTERM`) for HTTP & PGWire

- **Status:** Implemented on `p3/wave63-alpha2-rc4-operational-hardening` (RC4 candidate, pending Owner review)
- **Wave:** Wave 63 (`OD-P3-W63-001`, Track A)
- **Base Baseline:** Immutable RC3 `050dd05bc06e5457e5ffd5fce96b8ef2f00ed7db`

## Context
In RC3 (`050dd05bc0`), `crates/varta-cli/src/main.rs` exhibited three operational shutdown gaps:
1. It awaited only `tokio::signal::ctrl_c()` (`SIGINT`), causing Unix `SIGTERM` to terminate the process immediately with exit code `-15`.
2. It aborted the PGWire accept loop (`pg_handle.abort()`) without stopping/draining active connections.
3. It invoked fire-and-forget `handle.shutdown()` and exited `main()` immediately without awaiting `Engine::shutdown_and_wait().await`, risking incomplete drain or delayed lock release.

## Decision
1. **Unified signal handling (`varta-cli`):** Await both `SIGINT` and (on `#[cfg(unix)]`) `SIGTERM`. On the first signal, initiate coordinated graceful shutdown with a configurable bounded drain timeout (`--shutdown-timeout-secs`, default `10`, valid range `1..=300`).
2. **Coordinated listener stop & drain before engine close:**
   - Stop accepting new connections on **both** HTTP and PGWire listeners immediately (dropping bound `TcpListener`s).
   - Flip `/v1/ready` to `503 Service Unavailable` (`"draining"`) for existing HTTP keep-alive connections and invoke Hyper `graceful_shutdown()` on active HTTP connections.
   - Track active HTTP and PGWire connection tasks in bounded `tokio::task::JoinSet`s, reaping completed tasks on every accept iteration.
   - Drain HTTP and PGWire connections concurrently under the shared bounded deadline **while the shared `Engine` remains open**.
3. **Repeated-signal & deadline force-cancel:**
   - If a second `SIGINT`/`SIGTERM` arrives during draining, or if the drain deadline expires, cooperatively cancel all active queries via `ActiveQueryRegistry::cancel_all()` and `CancelRegistry::cancel_all()`, abort remaining transport connection tasks, and await their termination.
4. **Authoritative engine shutdown & lock release:**
   - Only after both listeners have stopped and drained/cancelled, invoke `shutdown_and_wait().await` on every registered secondary database and the primary engine, preserving all acknowledged transactions and deterministically releasing exclusive storage directory locks before exiting with code `0`.

## Backwards Compatibility & Scope
- Existing `ServerHandle::shutdown()`, `spawn_bound_loopback_server_with_adapter()`, and `spawn_loopback_server_with_adapter()` signatures remain unchanged.
- No unrelated storage, SQL, backup, or enterprise features are introduced in RC4.

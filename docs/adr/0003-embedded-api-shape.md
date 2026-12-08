# ADR-0003: Embedded Rust API Shape

- **Status:** Accepted
- **Date:** 2026-12-08

## Context
VartaDB must provide an ergonomic, secure-by-default async Rust API for embedded use while preserving explicit authentication, session boundaries, and bounded resource consumption.

## Decision
1. Expose three primary types in `varta-core`:
   - `Engine::open(config: EngineConfig) -> Result<Engine, VartaError>`
   - `Engine::authenticate(&self, creds: Credentials) -> Result<Session, VartaError>`
   - `Session::query(&self, vql: &str, params: Params) -> Result<QueryStream, VartaError>`
   - `Session::begin(&self) -> Result<Transaction, VartaError>`
2. No unauthenticated public superuser path exists by default; embedded callers must authenticate against the configured principal store (with one-time owner bootstrap during `init`).
3. `Transaction` exposes `query`, `commit`, and `rollback`, enforcing snapshot bounds and returning `UNKNOWN_COMMIT` if durability state becomes uncertain during commit.

## Consequences
- Consistent security and quota model across embedded and client/server deployments.

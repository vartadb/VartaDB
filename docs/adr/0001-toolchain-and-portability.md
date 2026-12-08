# ADR-0001: Toolchain Pinning, Safe Rust, and Portability Adapters

- **Status:** Accepted
- **Date:** 2026-12-08

## Context
VartaDB targets Linux (`x86_64`, `aarch64`), macOS (`aarch64`), and Windows (`x86_64`) from a single portable Rust codebase without Linux-only runtime assumptions.

## Decision
1. Pin Rust stable `1.100.1` via `rust-toolchain.toml` with `rustfmt` and `clippy` components.
2. Enforce `unsafe_code = "forbid"` at the workspace level for all first-party crates. Any future exception requires a dedicated ADR, security review, and targeted tests.
3. Isolate OS-specific filesystem primitives (exclusive directory locking, `fsync` on files and parent directories, atomic manifest replacement) behind internal portable traits in `varta-storage`, with native CI validation on Linux, macOS, and Windows.
4. Use Tokio for async network/session orchestration, bounded dedicated worker pools for CPU-heavy execution, and bounded blocking pools for synchronous file I/O and `fsync`.

## Consequences
- Cross-platform correctness is enforced early via CI.
- No unsafe memory shortcuts or Linux-only `io_uring` dependencies in P1.

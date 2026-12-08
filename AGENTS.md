# AGENTS.md — VartaDB Engineering Governance

This repository implements **VartaDB** (`vartadb`, query language `VQL`, extension `.vql`) according to [VartaDB_PRD.md](VartaDB_PRD.md). Preserve the original PRD; record architectural changes as ADRs under `docs/adr/` and propose material scope changes to the owner.

## Persistent Rules

1. **Inspect First & Preserve Work:** Never overwrite unrelated user files or delete data. Never publish or push without owner authorization.
2. **Track Progress:** Keep `docs/IMPLEMENTATION_PLAN.md` (task IDs, dependencies, status), `docs/adr/`, and `docs/STATUS.md` (baseline, tests, risks, next step) updated on every iteration.
3. **Escalation Boundary:** Resolve routine reversible design details independently and document them. Escalate irreversible format/security changes, license choice, and significant scope changes. Do not implement later phases (P2–P4) prematurely just to fill a checklist.
4. **Incremental Vertical Slices:** Follow `M0 → M1 → M2 → M3 → M4 → M5 → M6 → M7`. Every milestone must compile and include runnable positive and negative tests. Never replace unfinished functions with misleading success or production `TODO` stubs; return explicit `Unsupported` / `UNSUPPORTED_VERSION` errors for future-phase features.
5. **Security & Durability Invariants:**
   - `#![forbid(unsafe_code)]` is enforced by default across all first-party crates. Exceptions require an ADR, review, and tests.
   - Never block Tokio reactor threads or hold synchronous locks across `.await`.
   - Never log secrets, weaken authentication, disable `fsync`, suppress tests, or invent test/benchmark results.
   - Use isolated temporary directories for all tests.
6. **Acceptance Precedence:** Security & data integrity > compatibility > correctness of supported semantics > performance > feature count.

## Standard Verification Commands

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
cargo build --workspace --release
```

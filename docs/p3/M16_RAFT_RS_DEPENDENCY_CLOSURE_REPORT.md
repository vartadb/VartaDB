# M16-A Dependency Security Closure Report

- **Candidate SHA:** `fc91351d3b63a01cf38b137a22d7f0b9f3780354`
- **Cargo.lock SHA-256:** `10da7993d1baed651d9778bd5262ac52fb3536a0d4034eaa273d6decc49a4993`

---

## 1. Fork & Patch Audit (`vartadb/raft-rs`)

- **Upstream Base:** `tikv/raft-rs@b7a2521ac2fb5a68fab382eb62145f29ae1f4163` (`Apache-2.0`)
- **Patched Fork:** `https://github.com/vartadb/raft-rs.git`, branch `varta-b7a2521-security-patch`, commit `b0ab5ee60116a8c3ebddf4a484f6316087a17e09`
- **Exact Deviations from Upstream (4 lines total, 0 Raft protocol changes):**
  1. `Cargo.toml`: `fxhash = "0.2.1"` -> `rustc-hash = "1.1.0"`
  2. `src/lib.rs`: `type DefaultHashBuilder = std::hash::BuildHasherDefault<fxhash::FxHasher>;` -> `std::hash::BuildHasherDefault<rustc_hash::FxHasher>;`
  3. `harness/Cargo.toml`: `fxhash = "0.2.1"` -> `rustc-hash = "1.1.0"`
  4. `harness/tests/integration_cases/test_raft.rs`: `fxhash::FxHasher` -> `rustc_hash::FxHasher`

### 1.1 Hash Key Exposure Assessment
- `DefaultHashBuilder` in `raft-rs` hashes internal `u64` Raft `NodeId` keys (`ProgressTracker`, `MajorityConfig`, `votes`).
- Untrusted network bytes never enter `DefaultHashBuilder`; all peer connections require cluster-CA mTLS authentication (`rustls` + `WebPkiClientVerifier`) and bounded `TransportFrame` + `cluster_id`/`group_id` validation before `RawNode::step()`.
- `rustc-hash = "1.1.0"` (`Apache-2.0 / MIT`) is actively maintained and has zero `RUSTSEC` advisories.

---

## 2. Prohibited Dependency Verification (`cargo tree`)

- **`protobuf` v2 (`RUSTSEC-2024-0437`):** **ABSENT** from `varta-consensus` runtime and build graphs (`default-features = false, features = ["prost-codec"]`; build uses `prost-build v0.14.6` + `protobuf-src v1.1.0+21.5`).
- **`fxhash` (`RUSTSEC-2025-0057`):** **ABSENT** from `varta-consensus` runtime and build graphs.
- **`deny.toml`:** `unknown-git = "deny"` with explicit `allow-git = ["https://github.com/vartadb/raft-rs.git"]`.

---

## 3. `cargo-audit` & `cargo-deny` Execution

- **Local macOS:** `NOT RUN` (`cargo-audit` and `cargo-deny` binaries are not installed locally).
- **Remote Linux CI (`VartaDB CI` PR #7 `lint-and-audit` on `fc91351`):** **PASS (`1m19s`)** — `cargo-deny` (`advisories: ok`, `bans: ok` with `publish = false` + `version = "0.7.0"`, `licenses: ok`, `sources: ok`), `cargo-audit` **PASS** (zero unresolved vulnerabilities).

# M16-R01 Track A — Raft-rs Dependency Security & Supply Chain Qualification (`A01`–`A03`)

- **Branch / Worktree:** `p3/m16-a-raft-rs-foundation` (`/Users/daniel/DEV/VartaDB-wt-m16a-raftrs`)
- **Governance:** Stage 0 Dependency Security Closure complete (`2026-12-17`). Upstream `tikv/raft-rs@b7a2521ac2fb5a68fab382eb62145f29ae1f4163` forked to `vartadb/raft-rs` (`varta-b7a2521-security-patch` @ `b0ab5ee60116a8c3ebddf4a484f6316087a17e09`) with a minimal 4-line `fxhash -> rustc-hash 1.1.0` patch. Local `cargo-audit` / `cargo-deny` binaries are not installed on macOS (`NOT RUN` locally; mandatory in Linux `VartaDB CI` `.github/workflows/ci.yml`).

---

## 1. Candidate Version Comparison (`A01`)

| Dimension | Candidate 1: `raft = "0.7.0"` (crates.io) | Candidate 2: TiKV-pinned `raft-rs` (`[patch.crates-io]` `tikv/tikv`) | Candidate 3: Audited Upstream `tikv/raft-rs` `b7a2521` (Recommended) |
|---|---|---|---|
| **Exact Revision** | Tag `v0.7.0` (`10c6e9db6792b85c81784e44fc278f895d5f0ab0`, Mar 2023) | TiKV patches `raft`/`raft-proto` via `[patch.crates-io]` to `tikv/raft-rs` git commits | `b7a2521ac2fb5a68fab382eb62145f29ae1f4163` (2026-12-08, `ahead_by: 32` commits over `v0.7.0`) |
| **Fixes Since `0.7.0`** | Baseline (`0` fixes) | Includes selected TiKV backports/master commits | `#579` removes `protobuf` on `prost-codec`; `#589` unstable entries memory-leak fix; `#604` `ReadIndex` queue fix; `#606` Rust `1.100` Clippy fix; `#603` `prost 0.14` |
| **Rust `1.100.1` Compat** | Compiles with Clippy warnings on newer toolchains | Dependent on TiKV pinned commit | Verified `cargo check` **PASS** on `rustc 1.100.1` (`#606` Clippy fix included) |
| **`protobuf v2.28.0` (`RUSTSEC-2024-0437`)** | **PRESENT** (even with `prost-codec`, because `#579` landed in 2026) | Depends on pinned commit (`>= #579` eliminates it) | **ELIMINATED** when built with `default-features = false, features = ["prost-codec"]` |
| **`fxhash v0.2.1` (`RUSTSEC-2025-0057`)** | Present (direct dep) | Present unless patched | Present (direct dep; see §2 remediation plan) |
| **License** | `Apache-2.0` | `Apache-2.0` | `Apache-2.0` |
| **Recommendation** | Historical prototype reference only (`acb5e47`) | Reference for TiKV divergence | **RECOMMENDED** (`git = "https://github.com/tikv/raft-rs.git", rev = "b7a2521ac2fb5a68fab382eb62145f29ae1f4163"`, never floating `master`) |

---

## 2. Codec & Dependency Policy Audit (`A02`)

### 2.1 `protobuf-codec` vs `prost-codec`
- **`raft = "=0.7.0"` (`protobuf-codec`, observed in `tools/m16_raft_rs_eval`):**
  - `cargo tree -p raft -i protobuf` confirms `protobuf v2.28.0` is active in **both** runtime (`raft` -> `raft-proto` -> `protobuf`) and build-dependencies (`protobuf-build` -> `protobuf-codegen` -> `protobuf`).
  - **Blocks banking production:** `RUSTSEC-2024-0437` (uncontrolled recursion / stack overflow on untrusted unknown fields in `protobuf`).
- **`tikv/raft-rs` `@ b7a2521` with `default-features = false, features = ["prost-codec"]` (observed in isolated `raftrs_prost_eval`):**
  - `cargo check` **PASS** (`1m 04s`), `raft::eraftpb::Message` compiles and resolves via `prost v0.14.6`.
  - `cargo tree -i protobuf` confirms **`protobuf` is completely absent** from both runtime and build graphs.
  - Build-time uses `prost-build v0.14.6` + `protobuf-src v1.1.0+21.5` (`Apache-2.0`, build-only C++ `protoc` compilation; not linked into runtime binary).

### 2.2 `RUSTSEC-2025-0057` (`fxhash v0.2.1` Unmaintained) — **RESOLVED**
- **Upstream `b7a2521`:** `fxhash v0.2.1` (`Apache-2.0/MIT`) was a direct dependency used solely for `u64` `NodeId` maps (`DefaultHashBuilder` in `src/lib.rs:597` and `harness/tests/integration_cases/test_raft.rs:32`).
- **Hash Key Exposure Review:** All keys hashed via `DefaultHashBuilder` are internal `u64` Raft `NodeId`s (`ProgressTracker`, `votes`, `MajorityConfig`). Untrusted peer messages are authenticated by mTLS (`rustls`) and only configured cluster member `u64` IDs enter `ProgressTracker`.
- **Applied Minimal Patch (`vartadb/raft-rs` branch `varta-b7a2521-security-patch`, commit `b0ab5ee60116a8c3ebddf4a484f6316087a17e09`):**
  - Replaced `fxhash = "0.2.1"` with `rustc-hash = "1.1.0"` (`Apache-2.0/MIT`, actively maintained `FxHasher`) across `Cargo.toml`, `src/lib.rs`, `harness/Cargo.toml`, and `harness/tests/integration_cases/test_raft.rs` (4 lines total; zero Raft protocol changes).
  - **Upstream Test Verification BEFORE Patch (`b7a2521`, `prost-codec,default-logger`):** `209` integration + `50` unit + `2` `prost_codec` + `7` `datadriven` + `16` doctests = **`284 passed, 0 failed`**.
  - **Patched Fork Test Verification AFTER Patch (`b0ab5ee`, `prost-codec,default-logger`):** `209` integration + `50` unit + `2` `prost_codec` + `7` `datadriven` + `16` doctests = **`284 passed, 0 failed`**.
  - **`cargo tree --no-default-features --features "prost-codec"`:** Confirmed **`0` `fxhash`** and **`0` `protobuf` v2** in both runtime and build graphs.

---

## 3. Supply Chain Evidence & Policy (`A03`)

- **Locked SBOM & License Inventory:** Generated from actual `cargo metadata` on `b7a2521` + `prost-codec` in [M16_RAFT_RS_SBOM_AND_DEPS.json](M16_RAFT_RS_SBOM_AND_DEPS.json) (`73` locked packages; all `Apache-2.0`, `MIT`, `BSD-2-Clause`, `Unlicense`, `Zlib`, `Unicode-3.0`, or `MPL-2.0 OR MIT OR Apache-2.0` (`slog`) — zero GPL/AGPL copyleft dependencies).
- **`cargo-audit` & `cargo-deny`:** **`NOT RUN`** locally (tools not installed in environment; mandatory in `VartaDB CI` `.github/workflows/ci.yml` on Linux runner prior to any `phase-3-dev` merge).
- **Update & Pinning Policy:** Pin exact 40-char git `rev` (`b0ab5ee60116a8c3ebddf4a484f6316087a17e09` on `https://github.com/vartadb/raft-rs.git`, `default-features = false, features = ["prost-codec"]`) + verified `Cargo.lock`; `deny.toml` explicitly allows only `https://github.com/vartadb/raft-rs.git` under `allow-git`. Never use `branch = "master"`. Re-run `cargo-audit`, `cargo-deny`, `M16-A` fault injection, and fuzzing on any bump.

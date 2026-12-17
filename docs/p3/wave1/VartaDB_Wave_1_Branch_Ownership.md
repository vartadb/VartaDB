# VartaDB Wave 1 Branch & File Ownership Matrix

**Document ID:** `WAVE1-OWNERSHIP-001`  
**Purpose:** Enforce **zero overlapping file ownership** across all active, preparation, and planned Wave 1 branches so parallel worktrees never clobber `M16-A`, `M16-B`, `EP03-B`, `EP03-C`, or canonical PRDs.

---

## 1. Branch-to-Directory Ownership Table

| Branch | Track(s) | Worktree / Repo | Exclusive Write Ownership | Forbidden / Read-Only Paths |
|---|---|---|---|---|
| `p3/m16-a-raft-rs-foundation` / `p3/m16-a-evidence-hardening` | **A** | `VartaDB-wt-m16a-raftrs`, `VartaDB-wt-m16a-evidence-hardening` | `crates/varta-consensus*`, `M16-A` storage/raft integration & evidence (`target-m16a-raftrs`) | **DO NOT TOUCH** from any other branch |
| `p3/wave1-prototypes` | **Prototypes** | `VartaDB-wt-wave1-protos` | Isolated Wave 1 prototype experiments | **DO NOT TOUCH** from `p3/parallel-prep` |
| `p3/arch-m16b-enterprise-prep` | **B, K** | `VartaDB-wt-arch-m16b-enterprise` | `docs/p3/M16_B_MULTI_RAFT_ARCHITECTURE_PACKAGE.md`, `ENTERPRISE_ARCHITECTURE_CONTRACTS.md`, `VARTASCRIPT_COORDINATION_STATUS.md` | All `crates/*`, `docs/plan/VartaDB_PRD_V6.md` |
| `p3/ep03-b-compiler-runtime` | **C** | `VartaDB-wt-ep03b` | `EP03-B` frozen PR #5 (`crates/varta-script/*`, `EP03_B_*`) | All other `crates/*` |
| `p3/ep03-c-db-architecture-prep` | **C** | `VartaDB-wt-ep03c-prep` | `docs/p3/EP03_C_*.md` | All `crates/*` |
| `p3/parallel-prep` | **C, L, M** (Wave 1 Governance) | `VartaDB-p3-parallel` | `docs/p3/parallel_expansion/*`, `docs/p3/wave1/*` | `docs/plan/VartaDB_PRD_V*.md`, `LICENSE*`, `crates/*`, `phase-3-dev`, `main`, `VartaDB-wt-m16a-*`, `target-m16a-raftrs` |
| `p3/parallel-sql-expansion` | **D** | New worktree (post-approval) | `crates/varta-sql/*`, `crates/varta-ir/*` (SQL/window/CTE/view IR), `crates/varta-catalog/*` (view metadata) | `crates/varta-query/src/planner.rs` cost model, `crates/varta-pgwire/*`, `crates/varta-storage/*` |
| `p3/parallel-query-optimizer` | **E** | New worktree (post-approval) | `crates/varta-query/src/planner.rs`, `stats.rs`, `plan_cache.rs`, `tests/opt_*` | `crates/varta-sql/*`, `crates/varta-ir/*`, `crates/varta-pgwire/*`, `crates/varta-storage/*` |
| `p3/parallel-pg-compat` | **F** | New worktree (post-approval) | `crates/varta-pgwire/*` (new crate), `crates/varta-server/src/pgwire_host.rs` (thin wiring), `docs/adr/0020-*` | `crates/varta-sql/*`, `crates/varta-query/*`, `crates/varta-mysqlwire/*` |
| `p3/parallel-mysql-compat` | **G** | New worktree (post-approval) | `crates/varta-mysqlwire/*` (new crate), `docs/adr/0021-*` | `crates/varta-pgwire/*`, `crates/varta-storage/*`, `crates/varta-txn/*` |
| `p3/parallel-vartacache` | **H** | New worktree (post-approval) | `crates/varta-cache/*` (new crate), `crates/varta-cache-server/*`, `docs/adr/0022-*` | `crates/varta-storage/*`, `crates/varta-txn/*`, `crates/varta-core/*` |
| `p3/parallel-vartamigrate` | **I** | New worktree (post-approval) | `crates/varta-migrate/*` (new crate), `tests/migrate_*` | All engine crates (`varta-core`, `varta-storage`, `varta-txn`, `varta-query`) |
| `p3/parallel-varf-scale` | **J** | External runner / new worktree | `tools/bench_compare/*`, `docs/benchmarks/varf_scale/*`, `scripts/varf_scale/*` | All engine crates |
| `p3/m15-connector-ssi` / `p3/m15-studio-ssi` | **J (Ecosystem)** | `VartaDB-Connector`, `VartaDB-Studio` | Separate external repositories (`sdks/*`, `connectors/*`, `studio/*`) | `VartaDB` engine repo |

---

## 2. Shared Integration Chokepoints (Sequential Merge Only)

The following files are **shared integration surfaces** and must **never** be edited concurrently by multiple feature branches; changes land sequentially via dedicated integration PRs:
1. Root `Cargo.toml` (`workspace.members` when adding `varta-pgwire`, `varta-mysqlwire`, `varta-cache`, `varta-migrate`, `varta-consensus`).
2. `crates/varta-core/src/lib.rs` (engine composition root & `CapabilitiesResponse`).
3. `crates/varta-types/src/error.rs` (`ErrorCode` & `SQLSTATE` additions).
4. `docs/STATUS.md`, `docs/KNOWN_LIMITATIONS.md`, `docs/TEST_MATRIX.md`, `docs/validation_manifest.json`.
5. `docs/plan/VartaDB_PRD_V6.md` & `LICENSE*` (owner-only; never modified by feature branches).

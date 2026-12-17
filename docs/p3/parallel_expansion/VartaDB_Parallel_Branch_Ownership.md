# VartaDB Parallel Branch & File Ownership Matrix

**Purpose:** Guarantee **zero overlapping file ownership** across all active and planned parallel branches so worktrees can develop concurrently without merge conflicts or accidental clobbering of `M16-A`, `M16-B`, `EP03-C`, or canonical PRDs.

---

## 1. Branch-to-Directory Ownership Table

| Branch | Track | Worktree / Repo | Exclusive Write Ownership | Forbidden / Read-Only Paths |
|---|---|---|---|---|
| `p3/m16-a-raft-rs-foundation` / `p3/m16-a-evidence-hardening` | **A** | `VartaDB-wt-m16a-raftrs`, `VartaDB-wt-m16a-evidence-hardening` | `crates/varta-consensus*`, `M16-A` storage/raft integration & evidence | **DO NOT TOUCH** from any other branch |
| `p3/arch-m16b-enterprise-prep` | **B** | `VartaDB-wt-arch-m16b-enterprise` | `docs/p3/M16_B_MULTI_RAFT_ARCHITECTURE_PACKAGE.md`, `ENTERPRISE_ARCHITECTURE_CONTRACTS.md` | All `crates/*` |
| `p3/ep03-c-db-architecture-prep` | **B** | `VartaDB-wt-ep03c-prep` | `docs/p3/EP03_C_*.md` | All `crates/*` |
| `p3/m16-distributed-qualification-prep` | **B** | `VartaDB-wt-m16-qual-prep` | `docs/p3/M16_DISTRIBUTED_QUALIFICATION_PLAN.md` | All `crates/*` |
| `p3/parallel-prep` | **C** | `VartaDB-p3-parallel` | `docs/p3/parallel_expansion/*` | `docs/plan/VartaDB_PRD_V*.md`, `crates/*`, `phase-3-dev`, `main` |
| `p3/parallel-sql-expansion` | **D** | New worktree (post-approval) | `crates/varta-sql/*`, `crates/varta-ir/*` (SQL/window/CTE/view IR), `crates/varta-catalog/*` (view metadata), `crates/varta-core/tests/ep01_*`, `ep02_*` | `crates/varta-query/src/planner.rs` cost model, `crates/varta-pgwire/*`, `crates/varta-storage/*` |
| `p3/parallel-query-optimizer` | **E** | New worktree (post-approval) | `crates/varta-query/src/planner.rs`, `crates/varta-query/src/stats.rs` (new), `crates/varta-query/src/plan_cache.rs` (new), `crates/varta-query/tests/opt_*` | `crates/varta-sql/*`, `crates/varta-ir/*`, `crates/varta-pgwire/*`, `crates/varta-storage/*` |
| `p3/parallel-pg-compat` | **F** | New worktree (post-approval) | `crates/varta-pgwire/*` (new crate), `crates/varta-server/src/pgwire_host.rs` (thin wiring only), `docs/adr/0020-*` | `crates/varta-sql/*`, `crates/varta-query/*`, `crates/varta-mysqlwire/*` |
| `p3/parallel-mysql-compat` | **G** | New worktree (post-approval) | `crates/varta-mysqlwire/*` (new crate), `docs/adr/0021-*` | `crates/varta-pgwire/*`, `crates/varta-storage/*`, `crates/varta-txn/*` |
| `p3/parallel-vartacache` | **H** | New worktree (post-approval) | `crates/varta-cache/*` (new crate), `crates/varta-cache-server/*` (optional binary), `docs/adr/0022-*` | `crates/varta-storage/*`, `crates/varta-txn/*`, `crates/varta-core/*` |
| `p3/parallel-vartamigrate` | **I** | New worktree (post-approval) | `crates/varta-migrate/*` (new crate) or `tools/varta-migrate/*`, `tests/migrate_*` | All engine crates (`varta-core`, `varta-storage`, `varta-txn`, `varta-query`) |
| `p3/parallel-varf-scale` | **J** | New worktree / external runner | `tools/bench_compare/*`, `docs/benchmarks/varf_scale/*`, `scripts/varf_scale/*` | All engine crates (`varta-core`, `varta-storage`, `varta-txn`) |
| `p3/m15-connector-ssi` / `p3/m15-studio-ssi` | **K** | `VartaDB-Connector`, `VartaDB-Studio` | Separate repositories (`sdks/*`, `connectors/*`, `studio/*`) | `VartaDB` engine repo |

---

## 2. Shared Integration Chokepoints (Sequential Merge Only)

The following files are **shared integration surfaces** and must **never** be edited concurrently by multiple feature branches; changes are merged sequentially via dedicated integration PRs:
1. Root `Cargo.toml` (`workspace.members` list when adding `varta-pgwire`, `varta-mysqlwire`, `varta-cache`, `varta-migrate`).
2. `crates/varta-core/src/lib.rs` (engine entry points & `CapabilitiesResponse`).
3. `crates/varta-types/src/error.rs` (`ErrorCode` & `SQLSTATE` additions).
4. `docs/STATUS.md`, `docs/KNOWN_LIMITATIONS.md`, `docs/TEST_MATRIX.md`, `docs/validation_manifest.json`.

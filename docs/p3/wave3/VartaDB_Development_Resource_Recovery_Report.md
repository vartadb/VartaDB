# Track B (P0) — Development Resource Recovery & Disk Protection Report

**Document ID:** `WAVE3-TRACK-B-001`  
**Status:** `RESOURCE_PLAN_COMPLETE` (`GO` — Zero unsafe deletions; heavy workloads offloaded to remote CI)  
**Branch:** `p3/parallel-prep` | **Baseline:** `v0.2.0-alpha.1` / `0.2.0-dev`

---

## 1. Host Resource Inventory (Observed)

| Resource | Observed Value | Operational Impact |
|---|---|---|
| **CPU / Architecture** | `8` cores (`aarch64-apple-darwin`) | Single Cargo build saturates host; concurrent builds cause severe contention. |
| **Memory** | `8 GiB` RAM | Links (`rustc` + `lld`/Apple `ld`) + ASan fuzzers + multi-node clusters risk swap thrashing. |
| **Free Disk (`/dev/disk3s5`)** | `~2.3–2.4 GiB` free (`228 GiB` total, `99%` used) | **CRITICAL:** Insufficient for a second Cargo `target/` directory or `>=10 GB` datasets. |
| **Shared `target-m16a-raftrs`** | `~2.5 GiB` | Actively owned by isolated `M16-A` worktrees — **MUST NOT BE DELETED OR TOUCHED**. |
| **`fuzz/` corpus & artifacts** | `~139 MiB` | Preserved for regression reproducibility (`EP03-B` / `vql_sql_decoder`). |
| **Worktrees (`17`–`20` total)** | `~80 MiB` | Negligible footprint; tracked worktrees/branches preserved. |
| **`artifacts/`** | `~44 KiB` | Negligible footprint; governance evidence preserved. |

---

## 2. Hard Protection & Zero-Unsafe-Deletion Policy

1. **Protected Paths (Do Not Touch / Do Not Delete):**
   - `/Users/daniel/DEV/VartaDB-wt-m16a-raftrs`
   - `/Users/daniel/DEV/VartaDB-wt-m16a-evidence-hardening`
   - `/Users/daniel/DEV/VartaDB-wt-wave1-protos`
   - `/Users/daniel/DEV/target-m16a-raftrs`
2. **Prohibited Local Actions on `p3/parallel-prep`:**
   - **Zero** `cargo build`, `cargo test`, `cargo clippy`, or `cargo bench` executions in `/Users/daniel/DEV/VartaDB-p3-parallel`.
   - **Zero** `>=10 GB` physical dataset generation (`S-10G`, `S-100G`, `S-1T`).
   - **Zero** multi-node cluster soaks (`24h`, `72h`) or Linux ASan fuzzing (`900s`) locally.
3. **Permitted Local Actions:**
   - Documentation, JSON, SVG, and governance script validation (`python3 scripts/validate_governance.py --ci`).

---

## 3. Safe Recovery & Offload Strategy

| Category | Action | Reclaimed Space / Benefit | Safety |
|---|---|---|---|
| **Cargo Build Offload** | Route all Phase 3 feature compilation, `--all-features`, `--release`, and `6-SDK` live E2E to Remote CI (Track Q). | Saves `2.5–6.0 GiB` per branch locally. | `100%` safe (no local deletion). |
| **Scale & Soak Offload** | Route `S-10G`, `S-100G`, `S-1T`, `24h`, and `72h` runs to ephemeral cloud NVMe runners (Track Q). | Prevents `ENOSPC` on `2.3–2.4 GiB` local disk. | `100%` safe. |
| **Post-`M16-A` Slot Reuse (Owner-Triggered Only)** | Only **after** `M16-A` is formally closed and merged by the owner, reclaim `/Users/daniel/DEV/target-m16a-raftrs` (`~2.5 GiB`) for a single active local build slot if needed. | `~2.5 GiB` (post-closure only). | Gated on owner `M16-A` closure. |
| **Local `cargo clean` in Unrelated Worktrees** | Explicitly **NOT** executed automatically; requires owner inspection per worktree. | N/A | Zero risk of destroying in-flight work. |

---

## 4. Track B (P0) Recommendation
**`GO`** — Maintain strict zero-build discipline on `p3/parallel-prep`, keep all `M16-A` worktrees and `target-m16a-raftrs` untouched, and offload heavy builds, fuzzing, 6-SDK E2E, and `>=10 GB` scale runs to Remote CI (Track Q).

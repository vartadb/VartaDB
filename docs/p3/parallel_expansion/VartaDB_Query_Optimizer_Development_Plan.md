# VartaDB Query Optimizer Development Plan

**Track:** `E` (`p3/parallel-query-optimizer`) | **Status:** `DESIGN_PLAN` (`NO optimizer code changes implemented`)  
**Current Baseline:** `crates/varta-query/src/planner.rs` (`CollectionStats`, `PlanCost`, `PhysicalPlan::estimate_cost`, `extract_index_range` hardened in `VQL12`) and `crates/varta-query/src/spill.rs` (`EncryptedSpillSorter`).

---

## 1. Current Optimizer Capabilities & Limitations
- **What Exists:** `CollectionStats { doc_count, distinct_estimate }`, `PlanCost { estimated_rows, estimated_cost }`, rule-based `IndexRangeScan` vs `CollectionScan` selection, leading-conjunct `And` index range extraction (`VQL12` preserving short-circuit `TypeError` semantics), and `EncryptedSpillSorter` for bounded-memory sorts.
- **What Is Missing:** Persistent/auto-refreshed column histograms & NDV sketches, multi-predicate selectivity estimation, cost-based join ordering & join algorithm selection (Hash Join vs Index Nested Loop), predicate/projection pushdown across `DerivedTable`/views, prepared plan cache, `EXPLAIN ANALYZE`, and hash-aggregate/join spill-to-disk.

---

## 2. Workstreams & Technical Design

### 2.1 Statistics & Cardinality Estimation (`crates/varta-query/src/stats.rs`)
- **ANALYZE / Auto-Stats:** Bounded reservoir sampling (`VARTA_ANALYZE_SAMPLE_ROWS`, default `4,096`) producing per-field `ndv` (HyperLogLog / exact small-set), `null_fraction`, `min`/`max`, and equi-height histogram buckets (`<= 64` buckets).
- **Selectivity Model:** Independence assumption with capped correlation damping (`min(s1, s2) * sqrt(max(s1, s2))`) for conjunctive predicates; fallback to `1/10` (equality) and `1/3` (range) when stats are absent.

### 2.2 Cost Model, Join Ordering & Pushdown (`crates/varta-query/src/planner.rs`)
- **Cost Formula:** `cost = io_page_reads * W_IO + cpu_tuples * W_CPU + mem_spill_bytes * W_SPILL` (deterministic integer/fixed-point arithmetic so plan selection is reproducible across platforms).
- **Join Ordering:** Dynamic programming (DPccp / Selinger) for `<= 8` relations; greedy min-cost heuristic for `> 8` relations. Choose `HashJoin` (build smaller relation) vs `IndexNestedLoopJoin` (when inner join key is indexed and outer cardinality is small).
- **Predicate & Projection Pushdown:** Push deterministic, error-free predicates below `Join`, `DerivedTable`, and `View` boundaries **only** when semantic equivalence holds (never reorder across `TypeError`-prone expressions or `LEFT JOIN` null-producing sides).

### 2.3 Plan Cache & `EXPLAIN ANALYZE`
- **Plan Cache:** Bounded LRU (`max_cached_plans = 1,024`) keyed by `(tenant_id, catalog_version, semantic_mode, normalized_ir_hash, param_type_signature)`. Invalidated automatically on `Catalog::version()` bump (`S06`) or `ANALYZE` stats update.
- **`EXPLAIN ANALYZE`:** Executes the physical plan with `CancelToken` & `ExecutionLimits`, annotating every `PhysicalPlan` node with `actual_rows`, `actual_loops`, `elapsed_us`, `peak_mem_bytes`, and `spill_bytes`.

### 2.4 Memory Budgets & Spill-to-Disk
- Extend `EncryptedSpillSorter` pattern to **Grace Hash Join** and **External Hash Aggregate** using AEAD-encrypted temporary partitions under `spill_dir`, respecting `PolicyLimits.allow_spill` (`VQL09`/`L18`) and `ExecutionLimits.max_memory_bytes`.

### 2.5 Mandatory Semantic Equivalence Verification
- Every optimizer rule **must** pass differential `proptest` suites comparing optimized `PhysicalPlan` output against unoptimized `CollectionScan` reference execution across both `SemanticMode::VartaQl` and `SemanticMode::Sql` (`VQL12` invariant: `False and Error` / `TypeError` short-circuiting must never change).

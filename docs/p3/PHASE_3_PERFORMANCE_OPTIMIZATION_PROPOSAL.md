# Track F — Phase 3 Performance Optimization Proposal

**Status:** `PROPOSAL_ONLY` *(Frozen `M15` soak candidate `4528607` untouched.)*  
**Baseline:** Phase 2.6 Memory YCSB-B `43,569.0 ops/sec` | **Optimization Target:** **`48,000 ops/sec`**

## 1. Bottleneck Findings from Phase 2.6 & `M15` Benchmarks
1. **Collection-Level `SIREAD` on `CollectionScan`:** SQL `WHERE id = $k` currently falls back to `CollectionScan` in `varta-query`, triggering `record_read_collection` instead of point-key `record_read_point`, causing `26–72%` conservative `40001` aborts under write-heavy `Serializable` workloads (`m15_si_vs_ssi_bench`).
2. **Coordinator Mutex Contention:** `CoordinatorInner` uses a single `Mutex`; separating read-only snapshot lookup from commit serialization (`RwLock` / sharded bucketed `SIREAD` map) reduces read contention.
3. **Incremental MVCC & `SIREAD` Reclamation:** Background/batched incremental `gc_versions()` per collection avoids tail-latency spikes when reclaiming large version chains.
4. **Query Optimizer (`varta-query`):** Route primary-key equality predicates (`WHERE id = $k` / `_id == $k`) to `IndexPointGet` (`txn.get`) so `SI` and `SSI` avoid full-collection scans and false-positive `40001` aborts.

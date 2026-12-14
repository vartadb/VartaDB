# Track P06 — Non-Production Reference Applications (Synthetic Data)

- **Status:** `PREPARATION_COMPLETE` (builds on [REFERENCE_APPLICATIONS.md](REFERENCE_APPLICATIONS.md))
- **Branch:** `p3/parallel-prep`
- **Engine Modification Policy:** Zero engine modifications; uses only qualified `cab81fe` SQL, VartaQL, `Serializable` / `40001`, FK, CDC, and RBAC/masking APIs.

## Reference Blueprints & Unsupported Capability Notes
1. **Financial Ledger Simulation (`examples/ref_apps/ledger_sim`):** Double-entry debit/credit accounts under `IsolationLevel::Serializable`, `CHECK (bal >= 0)`, bounded 5-attempt `SQLSTATE 40001` retry loop. *Unsupported/Deferred:* cross-shard 2PC (`FMC06`), currency-aware fixed-point money types (`FMC01`).
2. **Inventory & Order Management (`examples/ref_apps/inventory_orders`):** Composite PK `(warehouse_id, sku_id)`, FK `orders.sku_id -> inventory.sku_id`, atomic multi-statement stock reservation & order creation. *Unsupported/Deferred:* `ON DELETE CASCADE` (`SQLC08`), `BEFORE/AFTER` triggers (`EP04`).
3. **Multi-Tenant SaaS (`examples/ref_apps/multi_tenant_saas`):** Per-tenant isolation, `RowFieldPolicy` masking on PII (`ssn`, `email`), guarded mutations for bulk deletes. *Unsupported/Deferred:* purpose-based access (`TD06`).
4. **CDC-Driven Dashboard (`examples/ref_apps/cdc_dashboard`):** Durable `cdc_poll` + `cdc_commit_offset` consumer with gap detection (`EvictWithGap`) and encrypted reopen resume. *Unsupported/Deferred:* `pgwire` push notifications (`LISTEN/NOTIFY`, `M17`).

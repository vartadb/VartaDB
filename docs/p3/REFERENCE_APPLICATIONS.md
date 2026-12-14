# Track H — Non-Production Reference Applications Specification

**Status:** `DESIGN_AND_SYNTHETIC_SPEC` *(Non-production demonstration specifications; synthetic data only.)*

1. **Inventory Management (`Serializable` + `ADR-0015` FK):** Prevents overselling under concurrent stock checks (`SELECT qty ...` → `UPDATE stock ...`) via `IsolationLevel::Serializable` + `40001` bounded retry.
2. **Financial Ledger Simulation (`Serializable` + Audit `ADR-0016`):** Double-entry synthetic postings (`debit` + `credit` in one `Serializable` txn) with `verify_durable_audit_chain()` verification. *(Not BI/financial-certified; `FMC01–10` remain `PLANNED`.)*
3. **Concurrent Banking Transfers (`Serializable` + `run_serializable`):** Multi-account transfer invariant (`SUM(bal) == constant`) with `40001` retry handling.
4. **Multi-Tenant SaaS (`TenantQuota` + `Serializable`):** Isolated tenant namespaces with RBAC, field masking, and `40001` conflict isolation.
5. **CDC-Driven Dashboards (`CdcStore` `ADR-0017`):** Consumes committed-only `cdc_poll` events with persistent `offsets.json` and `CdcGap` resync, excluding aborted `40001` transactions.

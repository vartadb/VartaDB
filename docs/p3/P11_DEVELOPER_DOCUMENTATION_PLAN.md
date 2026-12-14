# Track P11 — Developer Documentation & Branding Alignment

- **Status:** `PREPARATION_COMPLETE` (`VartaDB` and `VartaQL` branding preserved)
- **Branch:** `p3/parallel-prep`

## Documentation Coverage (Aligned to Frozen `cab81fe`)
- **SQL & VartaQL v0.4:** Explicit `QueryLanguage::{Sql, VartaQl}`, `language_version` (`0.4` vs `0.2-legacy`), `EXPLAIN` access paths (`IndexRangeScan`, `CompositeIndexLookup`, `CollectionScan`), `LEFT JOIN`, `GROUP BY`, `HAVING`, `WITH` CTEs, `UNION/INTERSECT/EXCEPT`, `INFORMATION_SCHEMA`.
- **Transaction Isolation & SDK Retries:** `SnapshotIsolation` vs `Serializable` (`ADR-0018`), `SQLSTATE 40001` (`ErrorCode::Conflict`) handling, bounded retry helpers across Rust, Python (`run_serializable`), TypeScript (`runSerializable`), Go (`RunSerializable`), Java (`isSerializationFailure`), and PHP (`isSerializationFailure`).
- **Reference Tutorials:** Financial ledger, inventory/orders, multi-tenant SaaS, CDC consumer resume.

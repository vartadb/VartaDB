# TD02 Architecture Review Checklist (`ADR-0020`)

- **RuleDef Catalog:** Versioned `RuleDef { name, version, scope_collections, assertion_sql, enabled, created_at_ns }` in `varta-catalog` with monotonic versioning.
- **Expression Grammar & Type Checking:** Pure declarative SQL `SELECT <bool_expr> FROM ...` lowered through `varta-sql` -> `varta-ir` (`IrEffect::ReadOnly`) -> `varta-query`; must return at most 1 row, 1 column of `Value::Bool(true)`. `Value::Bool(false)` or `Value::Null` fails closed (`ConstraintViolation`).
- **Determinism:** No arbitrary callbacks, UDFs, I/O, or network effects; evaluated over deterministic MVCC snapshot + transaction `write_set`.
- **Activation & Deactivation:** Pre-activation `Serializable` validation against existing `main` data; atomic catalog update + WAL `StorageOp::CreateRule` / `DropRule` + `ChainedAuditLog`.
- **Concurrent Activation & Commit Ordering:** Commit-time rule lookup under `Catalog` lock ensures in-flight transactions cannot bypass newly activated rules.
- **SI vs SSI Guarantees:** Writes to rule-governed collections require `IsolationLevel::Serializable` (auto-commit upgrades to `Serializable`; explicit `SnapshotIsolation` writes fail closed with `InvalidQuery`).
- **Multi-Collection & Predicate Tracking:** `execute_in_txn` registers `SsiTracker` SIREAD dependencies for all collections/indexes/rows read by `assertion_sql`, preventing write-skew (`40001`).
- **Main & CoW Branches:** Evaluated inside `tx` overlay, supporting `main` and `M14` CoW branches identically.
- **Historical Visibility:** `AS OF SYSTEM TIME` / `.as_of()` remain read-only and unaffected; rules govern forward mutations.
- **Schema Dependency:** `DROP COLLECTION`/`DROP TABLE` fails if an active `RuleDef` references that collection.
- **RBAC, Tenant & Masking:** Rule DDL requires `Permission::Admin` + tenant isolation; error messages (`VartaRule '<name>' v<ver> violated`) never disclose protected field values.
- **Resource Limits:** Bounded by `ExecutionLimits` (`max_scanned_rows`, `max_expr_depth`); exhaustion fails closed and aborts transaction.
- **WAL & Checkpoint Persistence:** `StorageOp::{CreateRule, DropRule}` and `#[serde(default)] rules: Vec<RuleDef>` in `CheckpointState` preserve backward compatibility with legacy checkpoints.
- **Audit & CDC:** `rule_create` / `rule_drop` audited in `ChainedAuditLog`; no duplicate or branch CDC events emitted.

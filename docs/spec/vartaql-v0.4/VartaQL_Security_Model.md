# VartaQL Security & Guarded Mutation Model (v0.4)

**Governing Resolutions:** PRD v1.6 §9 & §7B (`LS06`, `LS12`, `LS13`, `LS14`, `LS17`) | **Crates:** `varta-security`, `varta-core`, `varta-txn`, `varta-server`

---

## 1. Fail-Closed Authorization Before Evaluation (`LS06`, `L11`)

1. Every query (both VartaQL and SQL) passes through identical RBAC/ABAC/Tenant authorization via `varta-security` **before** expression evaluation, sorting, or schema disclosure.
2. **All referenced fields must be authorized:** Not only `.select(...)` outputs, but also `.where(...)` predicates, `.sort(...)` keys, `.group(...)` keys, `.aggregate(...)` operands, `.join(...)` keys, nested sub-paths (`address.secret_note`), and `EXPLAIN` metadata.
3. **NEVER substitute unauthorized fields with `Missing`:** Turning a forbidden field into `Missing` would leak masked data via `is_missing(...)` or corrupt predicates silently. Instead, any unauthorized field/collection reference MUST abort before execution with **`ErrorCode::Forbidden`**.
4. **Opaque External Diagnostics & Restricted Audit (`LS06`, `L11`):**
   - External client messages MUST NOT distinguish between an unauthorized hidden field/collection name and a nonexistent field (`FORBIDDEN` message must avoid leaking schema structure or row counts).
   - Exact denial details (`principal`, `tenant`, `collection`, `hidden_field`, `request_id`, `policy_epoch`) are written exclusively to the redacted tamper-evident `ChainedAuditLog` readable only by privileged security auditors.

---

## 2. Admin-Owned Protected Collection Policy (`LS13`)

- Policies marking collections/fields as protected, row-level filtered, masked, or requiring guarded mutations (`set_guarded_mutation_required`) are **owned solely by authorized server/tenant admins** — never definable or weaken-able by unprivileged query/contract callers (`S06`/`L18` policy intersection).
- **Mandatory Coverage Across All Entry Points:** Every write path MUST enforce identical protected-collection rules:
  - Native VartaQL (`.insert`, `.update`, `.delete`, `transaction: ...`)
  - SQL S1/S2 (`INSERT`, `UPDATE`, `DELETE`)
  - Embedded `Session` / `Transaction`, HTTP `/v1` routes, SDKs, CLI, future bulk/import & cascade operations.
  - **DDL & Maintenance Rules:** Dropping a protected collection (`DROP COLLECTION`/`DROP TABLE`) or restoring/migrating into an existing namespace requires explicit `Admin`/`Owner` privilege, separate audit entry, and cannot silently drop protected policies. Never leave an alternate bypass path (`L20d`).

---

## 3. Atomic Guarded Mutation & Approval Protocol (`LS14`, `L19`, `L20a–d`)

```text
  1. Register `change <name>` (Admin/Writer) -> stores immutable intent + version
  2. `preview <name>` (Authorized Reader/Proposer)
       -> captures redacted diff, affected count, & binds opaque preview_id to:
          (intent_version, canonical_param_digest, tenant, subject, branch,
           policy_epoch, catalog_epoch, target_ids_digest, collection_mutation_epoch, expires_at)
       -> Zero mutations / zero external side effects!
  3. `approve <preview_id>` (Authorized Approver; separation-of-duties != proposer when enabled)
  4. `execute change <preview_id>` (+ optional idempotency request_id)
       -> Inside serialized commit coordinator (`varta-core`/`varta-txn`):
          a) Reauthorize current subject/tenant & verify approval not expired/replayed
          b) Verify policy_epoch, catalog_epoch, and collection_mutation_epoch match current state
          c) Re-evaluate target filter & guards against current live committed data
          d) If ANY mismatch/stale insert/policy change -> abort `CONFLICT` (do not consume as success)
          e) Atomically consume single-use approval token + bind idempotency outcome + WAL fsync commit
```

- **Unknown Commit Safety:** If client loses connection during step `4e`, client receives `UNKNOWN_COMMIT` (or network error) and MUST call `GET /v1/idempotency/{request_id}` (`lookupRequestId`) — **never blind-retry an approval execution**.

---

## 4. Plan Cache Identity & Privilege Revalidation

Plan/IR caches MUST key on `(language, language_version, normalized_ir, catalog_version, param_type_signature, policy_epoch)`. Principals and permissions MUST be revalidated on **every** execution and commit (`SEC-07`); no global privilege caching across sessions or across snapshots.

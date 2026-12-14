# Track D — `SQLC08` SQL:2023 Preparation (Design Only)

**Status:** `PREPARED_ONLY` *(No production `SQLC08` code implemented; `SQLC01` remains `UNRESOLVED_NORMATIVE_ACCESS`.)*

## 1. Feature Gap Matrix (`SQLC02–07` Baseline vs `SQLC08` / `EP02`)
| Feature Area | Phase 2.6 (`SQLC02–07`) | Phase 3 (`EP02` / `SQLC08`) |
| --- | --- | --- |
| Window Functions (`OVER`, `PARTITION BY`, `ORDER BY`, frames) | `UNSUPPORTED` | `PLANNED` (`varta-sql` → `varta-ir` `IrWindow` → `varta-query`) |
| Recursive CTEs (`WITH RECURSIVE`) | `UNSUPPORTED` (nonrecursive `WITH` only) | `PLANNED` (bounded max depth & row limits) |
| Temporary Tables (`CREATE TEMP TABLE`) | `UNSUPPORTED` | `PLANNED` (session-scoped catalog overlay) |
| Full Core SQL:2023 Predicates & Aggregates | Scoped S2 subset | `PLANNED` (pending `SQLC01` ISO text access) |

## 2. Grammar, Shared `varta-ir` & Dependency Assessment
- `varta-sql` parses `OVER (...)`, `WITH RECURSIVE`, and `CREATE TEMPORARY TABLE` into typed `varta-ir` nodes (`IrWindowSpec`, `IrRecursiveCte`, `IrTempTable`), never translating SQL to VartaQL text.
- **Hard Prerequisites:** `SQLC01` normative access resolution, `M15` SSI completion, and `VARF` `VF-029` / `VF-031` fixture expansion.

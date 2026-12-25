# ADR-0034: `TIMESTAMPTZ` UTC Representation & Native `UUID` Column Semantics

- **Status:** `PROPOSED` (Implemented on `p3/wave65-pg-compat-p2`)
- **Wave:** Wave 65 Track E (PostgreSQL Compatibility Phase 2 & JSONB Hardening)
- **Base Baseline:** `0df95cb` (PR #29 native JSONB merged onto RC5 `9e0d268418`)
- **Crates Affected:** `varta-types`, `varta-catalog`, `varta-vql`, `varta-sql`, `varta-query`, `varta-core`, `varta-pgwire-proto`

---

## 1. Context

During Wave 65 PostgreSQL compatibility auditing:

1. **`TIMESTAMPTZ`:** `varta_types::Timestamp(i64)` already stored UTC nanoseconds since Unix epoch and `information_schema.columns` / `engine_bridge.rs` mapped `FieldType::Timestamp` to PGWire OID `1184`. However:
   - `varta-sql` rejected `TIMESTAMPTZ`, `TIMESTAMP WITH TIME ZONE`, `TIMESTAMP WITHOUT TIME ZONE`, `CAST(... AS TIMESTAMPTZ)`, and `TIMESTAMPTZ '...'` literals.
   - `Timestamp::parse_rfc3339` rejected PostgreSQL short timezone offsets (`+00`, `+07`, `-05`, `+0700`), and `varta-query/src/eval.rs` rejected space-separated timestamps (`'2026-12-10 10:00:00+07:00'`).
   - `varta-pgwire-proto/src/codec.rs` lacked `PgTypeOid::Timestamptz = 1184`, `map_adapter_type_to_pg_oid(AdapterType::Timestamp)` returned `1114` instead of `1184`, and `format_pg_timestamp` omitted the `+00` UTC offset suffix.
   - `parse_pg_temporal` checked `rest.contains('-')` across the whole time tail rather than parsing an actual timezone offset suffix.

2. **`UUID`:** `pg_type` already advertised `(2950, "uuid", 16, "b", 2951)` and `format_type(2950, _)` returned `"uuid"`, but:
   - `varta-sql` rejected `UUID` column types, `UUID '...'` literals, `CAST(... AS UUID)`, `DEFAULT gen_random_uuid()`, and `gen_random_uuid()`.
   - `varta-catalog::FieldDef` had no UUID validation or default metadata.
   - `varta-pgwire-proto` decoded binary OID `2950` as UTF-8 text instead of PostgreSQL's 16-byte raw binary UUID format.

## 2. Decision

1. **`TIMESTAMPTZ` — UTC instant model (`Timestamp(i64)` nanoseconds):**
   - Preserve `Timestamp(i64)` (signed nanoseconds since Unix epoch `1970-01-01T00:00:00Z`) with zero storage-format changes.
   - Add `Timestamp::parse_pg_timestamp` accepting RFC-3339, space-separated ISO, date-only, short offsets (`±HH`, `±HHMM`, `±HH:MM`), and naive timestamps normalized to UTC. Reject invalid dates, times, leap years, and out-of-range offsets (`oh > 23` or `om > 59`).
   - Wire `TIMESTAMPTZ`, `TIMESTAMP WITH TIME ZONE`, and `TIMESTAMP WITHOUT TIME ZONE` in `varta-sql` (`CREATE TABLE`, `CAST`, typed literals) and unify `planner.rs`, `eval.rs`, and `engine_bridge.rs` on `Timestamp::parse_pg_timestamp`.
   - Add `PgTypeOid::Timestamptz = 1184` in `codec.rs`, map `AdapterType::Timestamp` to `PgTypeOid::Timestamptz` (`1184`), and emit `+00` suffix in `format_pg_timestamp`.
   - **Honest limitations:**
     - No per-session `TimeZone` GUC (`SET TimeZone` is not applied to output formatting; output is always UTC `+00`).
     - No separate naive wall-clock storage type (`TIMESTAMP WITHOUT TIME ZONE` normalizes naive inputs to UTC `Timestamp(i64)` and shares OID `1184` on output).
     - PGWire binary format (`1114`/`1184`) and text format truncate sub-microsecond nanoseconds to PostgreSQL microsecond precision (`i64` micros since `2000-01-01T00:00:00Z`), matching PostgreSQL's wire precision.

2. **`UUID` — validated canonical text metadata (`FieldDef::is_uuid` + `default_gen_uuid`):**
   - Avoid a breaking `Value::Uuid([u8; 16])` enum / storage-format change in this slice; mirror PR #29's `FieldDef::is_jsonb` pattern:
     - `#[serde(default, skip_serializing_if = "std::ops::Not::not")] pub is_uuid: bool`
     - `#[serde(default, skip_serializing_if = "std::ops::Not::not")] pub default_gen_uuid: bool`
   - Validate via `varta_types::normalize_uuid` (RFC-4122/9562 canonical lowercase hyphenated `8-4-4-4-12`), rejecting malformed strings with `ErrorCode::TypeError`.
   - Support `CREATE TABLE ... (id UUID PRIMARY KEY DEFAULT gen_random_uuid())`, `UUID '...'`, `CAST(... AS UUID)`, `gen_random_uuid()` scalar calls (both `SELECT` and `INSERT ... VALUES (gen_random_uuid())`), and automatic population + canonical lowercase normalization on `INSERT`.
   - Expose `udt_name = 'uuid'` and `column_default = 'gen_random_uuid()'` in `information_schema.columns`.
   - Add `PgTypeOid::Uuid = 2950` (`type_size = 16`), decode 16-byte binary UUIDs and validate text UUIDs in `decode_pg_param`, and use `map_field_def_to_pg_oid` for parameter OID inference and `Describe Statement`.
   - Reject unsupported column `DEFAULT <expr>` clauses explicitly with `UnsupportedFeature` (`0A000`) and `DEFAULT gen_random_uuid()` on non-string/non-UUID columns with `TypeError`.
   - **Honest limitations:**
     - `SimpleQuery` / `Execute` `RowDescription` OIDs from `AdapterPositionalResult::Rows` currently carry `AdapterType::Text` (OID `25`) until `AdapterType::Uuid` is plumbed from `varta-core`.
     - Compact 16-byte on-disk `Value::Uuid` storage is deferred to a future format-versioned ADR.

## 3. Consequences

- Full backward compatibility with existing RC5 snapshots and catalogs (`#[serde(default)]` defaults both new `FieldDef` flags to `false`).
- Consistent UTC normalization and comparison across SQL literals, casts, parameters, and PGWire OID `1184`.
- Native UUID validation, generation, and 16-byte binary parameter decoding without speculative storage churn.

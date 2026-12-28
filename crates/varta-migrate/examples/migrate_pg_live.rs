//! Live PostgreSQL 16 -> VartaDB migration harness executed in CI when a PG16 daemon is available.
//!
//! Strictly read-only on PostgreSQL (only SELECT queries against `information_schema`, `pg_catalog`,
//! and user tables via `psql` subprocess arguments — zero shell interpolation, zero raw identifier
//! concatenation).
//!
//! Usage:
//!   PG_CONNINFO="host=127.0.0.1 port=5432 user=postgres password=... dbname=staging" \
//!     cargo run -p varta-migrate --example migrate_pg_live -- \
//!       --output-dir /tmp/varta-mig-out \
//!       --checkpoint /tmp/varta-mig-out/checkpoint.json \
//!       --batch-size 64 \
//!       [--report-only] [--fail-on-batch table:batch_idx] [--target-dir /tmp/varta-mig-db]

#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value as JsonValue;
use varta_engine_adapter::{Credentials, EncryptionKey, ExperimentalEngineAdapter, SecretString};
use varta_migrate::{
    assess_compatibility, dry_run_convert, migrate_source_to_engine_full, quote_pg_ident,
    quote_pg_literal, schema_fingerprint_sha256, topological_table_order, CellValue,
    FullMigrationReport, LogicalRow, PgCheckConstraint, PgColumn, PgFkAction, PgForeignKey,
    PgIdentitySpec, PgIndex, PgSequence, PgTable, PgTableMetadata, PgUniqueConstraint,
    SourceDialect, SyntheticPgSource,
};

struct CliArgs {
    output_dir: PathBuf,
    checkpoint: PathBuf,
    target_dir: Option<PathBuf>,
    batch_size: usize,
    report_only: bool,
    fail_on_batch: Option<(String, usize)>,
}

fn parse_args() -> CliArgs {
    let args: Vec<String> = std::env::args().collect();
    let mut output_dir = std::env::temp_dir().join("varta-migrate-live-out");
    let mut checkpoint: Option<PathBuf> = None;
    let mut target_dir: Option<PathBuf> = None;
    let mut batch_size = 64usize;
    let mut report_only = false;
    let mut fail_on_batch: Option<(String, usize)> = None;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--output-dir" => {
                i += 1;
                output_dir = PathBuf::from(&args[i]);
            }
            "--checkpoint" => {
                i += 1;
                checkpoint = Some(PathBuf::from(&args[i]));
            }
            "--target-dir" => {
                i += 1;
                target_dir = Some(PathBuf::from(&args[i]));
            }
            "--batch-size" => {
                i += 1;
                batch_size = args[i].parse().expect("valid --batch-size");
            }
            "--report-only" => {
                report_only = true;
            }
            "--fail-on-batch" => {
                i += 1;
                let spec = &args[i];
                let (tbl, idx) = spec
                    .split_once(':')
                    .expect("--fail-on-batch expects table:index");
                fail_on_batch = Some((tbl.to_string(), idx.parse().expect("valid batch index")));
            }
            other => panic!("unknown argument: {other}"),
        }
        i += 1;
    }

    let checkpoint = checkpoint.unwrap_or_else(|| output_dir.join("checkpoint.json"));
    CliArgs {
        output_dir,
        checkpoint,
        target_dir,
        batch_size,
        report_only,
        fail_on_batch,
    }
}

fn run_psql(conninfo: &str, sql: &str) -> String {
    let mut cmd = Command::new("psql");
    if !conninfo.is_empty() {
        cmd.arg(conninfo);
    }
    let out = cmd
        .arg("-v")
        .arg("ON_ERROR_STOP=1")
        .arg("-At")
        .arg("-F")
        .arg("\t")
        .arg("-c")
        .arg(sql)
        .output()
        .expect("failed to execute psql");
    assert!(
        out.status.success(),
        "psql failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8 output")
}

fn json_to_cell(v: &JsonValue, pg_type: &str) -> CellValue {
    let ty = pg_type.to_ascii_lowercase();
    match v {
        JsonValue::Null => CellValue::Null,
        JsonValue::Bool(b) => CellValue::Bool(*b),
        JsonValue::Number(n) => {
            if ty.contains("numeric") || ty.contains("decimal") {
                CellValue::Decimal(n.to_string())
            } else if let Some(i) = n.as_i64() {
                CellValue::Int(i)
            } else {
                CellValue::Text(n.to_string())
            }
        }
        JsonValue::String(s) => {
            if ty == "bytea" {
                if let Some(hex) = s.strip_prefix("\\x") {
                    let mut bytes = Vec::with_capacity(hex.len() / 2);
                    let raw = hex.as_bytes();
                    let mut j = 0usize;
                    while j + 1 < raw.len() {
                        if let Ok(b) = u8::from_str_radix(&hex[j..j + 2], 16) {
                            bytes.push(b);
                        }
                        j += 2;
                    }
                    CellValue::Bytes(bytes)
                } else {
                    CellValue::Bytes(s.as_bytes().to_vec())
                }
            } else if ty.contains("numeric") || ty.contains("decimal") {
                CellValue::Decimal(s.clone())
            } else if ty.contains("timestamp") || ty == "date" {
                CellValue::Timestamp(s.clone())
            } else {
                CellValue::Text(s.clone())
            }
        }
        other => CellValue::Text(other.to_string()),
    }
}

fn parse_pg_array_text(raw: &str) -> Vec<String> {
    let inner = raw.trim().trim_start_matches('{').trim_end_matches('}');
    if inner.is_empty() {
        return Vec::new();
    }
    inner
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_string())
        .collect()
}

fn strip_check_prefix(def: &str) -> String {
    let t = def.trim();
    if let Some(rest) = t.strip_prefix("CHECK ") {
        rest.trim().to_string()
    } else if let Some(rest) = t.strip_prefix("CHECK(") {
        format!("({rest}")
    } else {
        t.to_string()
    }
}

fn discover_pg_source(conninfo: &str, load_rows: bool) -> SyntheticPgSource {
    let mut source = SyntheticPgSource::new();

    // Standalone sequences not owned by a table identity/serial column.
    let seq_raw = run_psql(
        conninfo,
        "SELECT s.schemaname, s.sequencename, s.start_value, s.increment_by, \
                COALESCE(s.min_value::text, ''), COALESCE(s.max_value::text, ''), s.cycle, \
                COALESCE(s.last_value::text, '') \
         FROM pg_sequences s \
         WHERE s.schemaname = 'public' \
           AND NOT EXISTS ( \
             SELECT 1 FROM pg_depend d \
             JOIN pg_class c ON c.oid = d.objid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = s.schemaname AND c.relname = s.sequencename \
               AND d.deptype IN ('a', 'i') \
           ) \
         ORDER BY s.sequencename;",
    );
    for line in seq_raw.lines().filter(|l| !l.trim().is_empty()) {
        let p: Vec<&str> = line.split('\t').collect();
        if p.len() < 8 {
            continue;
        }
        let last_val = (!p[7].is_empty()).then(|| p[7].parse::<i64>().expect("seq last_value"));
        source.add_sequence(PgSequence {
            schema: p[0].to_string(),
            name: p[1].to_string(),
            start_value: p[2].parse().expect("seq start"),
            increment_by: p[3].parse().expect("seq inc"),
            min_value: (!p[4].is_empty()).then(|| p[4].parse().expect("seq min")),
            max_value: (!p[5].is_empty()).then(|| p[5].parse().expect("seq max")),
            cycle: p[6] == "t",
            last_value: last_val,
            is_called: last_val.is_some(),
        });
    }

    let tables_raw = run_psql(
        conninfo,
        "SELECT table_name FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY table_name;",
    );
    let table_names: Vec<String> = tables_raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    assert!(!table_names.is_empty(), "no tables found in public schema");

    for tbl_name in &table_names {
        let tbl_lit = quote_pg_literal(tbl_name);
        let tbl_ident = quote_pg_ident(tbl_name);

        let pk_raw = run_psql(
            conninfo,
            &format!(
                "SELECT kcu.column_name FROM information_schema.table_constraints tc \
                 JOIN information_schema.key_column_usage kcu \
                   ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema \
                 WHERE tc.table_schema = 'public' AND tc.table_name = {tbl_lit} \
                   AND tc.constraint_type = 'PRIMARY KEY' ORDER BY kcu.ordinal_position;"
            ),
        );
        let pks: HashSet<String> = pk_raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        let trig_cnt: usize = run_psql(
            conninfo,
            &format!(
                "SELECT count(*) FROM information_schema.triggers \
                 WHERE event_object_schema = 'public' AND event_object_table = {tbl_lit};"
            ),
        )
        .trim()
        .parse()
        .unwrap_or(0);

        let cols_raw = run_psql(
            conninfo,
            &format!(
                "SELECT column_name, format_type(a.atttypid, a.atttypmod), is_nullable, \
                        is_identity, COALESCE(identity_generation, ''), \
                        COALESCE(column_default, ''), COALESCE(generation_expression, ''), \
                        COALESCE(pg_get_serial_sequence('public.' || quote_ident(table_name), column_name), '') \
                 FROM information_schema.columns c \
                 JOIN pg_class cls ON cls.relname = c.table_name \
                 JOIN pg_namespace ns ON ns.oid = cls.relnamespace AND ns.nspname = c.table_schema \
                 JOIN pg_attribute a ON a.attrelid = cls.oid AND a.attname = c.column_name \
                 WHERE c.table_schema = 'public' AND c.table_name = {tbl_lit} \
                 ORDER BY c.ordinal_position;"
            ),
        );

        let mut columns = Vec::new();
        let mut meta = PgTableMetadata::default();
        for line in cols_raw.lines().filter(|l| !l.trim().is_empty()) {
            let p: Vec<&str> = line.split('\t').collect();
            assert!(p.len() >= 8, "unexpected column metadata: {line}");
            let col_name = p[0].to_string();
            let pg_type = p[1].to_string();
            let nullable = p[2] == "YES";
            let is_identity = p[3] == "YES";
            let id_gen = p[4];
            let col_default = p[5];
            let gen_expr = p[6];
            let serial_seq = p[7];

            if !gen_expr.is_empty() {
                meta.generated_expressions
                    .insert(col_name.clone(), gen_expr.to_string());
            }

            if is_identity || !serial_seq.is_empty() {
                let seq_short = serial_seq
                    .rsplit('.')
                    .next()
                    .unwrap_or(serial_seq)
                    .trim_matches('"')
                    .to_string();
                let seq_lookup = if !seq_short.is_empty() {
                    let seq_lit = quote_pg_literal(&seq_short);
                    run_psql(
                        conninfo,
                        &format!(
                            "SELECT start_value, increment_by, COALESCE(min_value::text,''), \
                                    COALESCE(max_value::text,''), cycle, COALESCE(last_value::text,'') \
                             FROM pg_sequences WHERE schemaname = 'public' AND sequencename = {seq_lit};"
                        ),
                    )
                } else {
                    String::new()
                };
                let sp: Vec<&str> = seq_lookup.trim().split('\t').collect();
                let (start_v, inc_v, min_v, max_v, cyc, last_v) = if sp.len() >= 6 {
                    (
                        sp[0].parse::<i64>().ok(),
                        sp[1].parse::<i64>().unwrap_or(1),
                        (!sp[2].is_empty())
                            .then(|| sp[2].parse::<i64>().ok())
                            .flatten(),
                        (!sp[3].is_empty())
                            .then(|| sp[3].parse::<i64>().ok())
                            .flatten(),
                        sp[4] == "t",
                        (!sp[5].is_empty())
                            .then(|| sp[5].parse::<i64>().ok())
                            .flatten(),
                    )
                } else {
                    (Some(1), 1, Some(1), Some(i64::MAX), false, None)
                };
                meta.identities.push(PgIdentitySpec {
                    column: col_name.clone(),
                    sequence_name: if seq_short.is_empty() {
                        format!("{tbl_name}_{col_name}_seq")
                    } else {
                        seq_short
                    },
                    always: is_identity && id_gen.eq_ignore_ascii_case("ALWAYS"),
                    increment_by: inc_v,
                    start_value: start_v,
                    min_value: min_v,
                    max_value: max_v,
                    cycle: cyc,
                    last_value: last_v,
                    is_called: last_v.is_some(),
                });
            } else if !col_default.is_empty() && !col_default.starts_with("nextval(") {
                meta.unsupported_features.push(format!(
                    "column '{col_name}' DEFAULT '{col_default}' requires manual review on RC5"
                ));
            }

            columns.push(PgColumn {
                name: col_name.clone(),
                pg_type,
                nullable,
                is_primary_key: pks.contains(&col_name),
            });
        }

        // UNIQUE constraints
        let uq_raw = run_psql(
            conninfo,
            &format!(
                "SELECT con.conname, array_agg(att.attname ORDER BY u.ord) \
                 FROM pg_constraint con \
                 JOIN pg_class rel ON rel.oid = con.conrelid \
                 JOIN pg_namespace ns ON ns.oid = rel.relnamespace \
                 JOIN unnest(con.conkey) WITH ORDINALITY AS u(attnum, ord) ON true \
                 JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = u.attnum \
                 WHERE ns.nspname = 'public' AND rel.relname = {tbl_lit} AND con.contype = 'u' \
                 GROUP BY con.conname ORDER BY con.conname;"
            ),
        );
        for line in uq_raw.lines().filter(|l| !l.trim().is_empty()) {
            let p: Vec<&str> = line.split('\t').collect();
            if p.len() >= 2 {
                meta.unique_constraints.push(PgUniqueConstraint {
                    name: p[0].to_string(),
                    columns: parse_pg_array_text(p[1]),
                });
            }
        }

        // FOREIGN KEY constraints (including action codes and deferrable flag)
        let fk_raw = run_psql(
            conninfo,
            &format!(
                "SELECT con.conname, \
                        (SELECT array_agg(a.attname ORDER BY k.ord) FROM unnest(con.conkey) WITH ORDINALITY k(attnum, ord) JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum), \
                        frel.relname, \
                        (SELECT array_agg(a.attname ORDER BY k.ord) FROM unnest(con.confkey) WITH ORDINALITY k(attnum, ord) JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.attnum), \
                        con.confdeltype, con.confupdtype, con.condeferrable \
                 FROM pg_constraint con \
                 JOIN pg_class rel ON rel.oid = con.conrelid \
                 JOIN pg_namespace ns ON ns.oid = rel.relnamespace \
                 JOIN pg_class frel ON frel.oid = con.confrelid \
                 WHERE ns.nspname = 'public' AND rel.relname = {tbl_lit} AND con.contype = 'f' \
                 ORDER BY con.conname;"
            ),
        );
        for line in fk_raw.lines().filter(|l| !l.trim().is_empty()) {
            let p: Vec<&str> = line.split('\t').collect();
            if p.len() >= 7 {
                meta.foreign_keys.push(PgForeignKey {
                    name: p[0].to_string(),
                    columns: parse_pg_array_text(p[1]),
                    referenced_table: p[2].to_string(),
                    referenced_columns: parse_pg_array_text(p[3]),
                    on_delete: PgFkAction::from_pg_code(p[4]),
                    on_update: PgFkAction::from_pg_code(p[5]),
                    deferrable: p[6] == "t",
                });
            }
        }

        // CHECK constraints
        let chk_raw = run_psql(
            conninfo,
            &format!(
                "SELECT con.conname, pg_get_constraintdef(con.oid) \
                 FROM pg_constraint con \
                 JOIN pg_class rel ON rel.oid = con.conrelid \
                 JOIN pg_namespace ns ON ns.oid = rel.relnamespace \
                 WHERE ns.nspname = 'public' AND rel.relname = {tbl_lit} AND con.contype = 'c' \
                 ORDER BY con.conname;"
            ),
        );
        for line in chk_raw.lines().filter(|l| !l.trim().is_empty()) {
            let p: Vec<&str> = line.split('\t').collect();
            if p.len() >= 2 {
                meta.check_constraints.push(PgCheckConstraint {
                    name: p[0].to_string(),
                    expression: strip_check_prefix(p[1]),
                });
            }
        }

        // Secondary indexes (excluding constraint-backed indexes)
        let idx_raw = run_psql(
            conninfo,
            &format!(
                "SELECT ic.relname, am.amname, ix.indisunique, \
                        COALESCE(pg_get_expr(ix.indpred, ix.indrelid), ''), \
                        (ix.indexprs IS NOT NULL), \
                        (SELECT array_agg(COALESCE(a.attname, '<expr>') ORDER BY k.ord) \
                         FROM unnest(ix.indkey::int2[]) WITH ORDINALITY k(attnum, ord) \
                         LEFT JOIN pg_attribute a ON a.attrelid = ix.indrelid AND a.attnum = k.attnum) \
                 FROM pg_index ix \
                 JOIN pg_class tc ON tc.oid = ix.indrelid \
                 JOIN pg_namespace ns ON ns.oid = tc.relnamespace \
                 JOIN pg_class ic ON ic.oid = ix.indexrelid \
                 JOIN pg_am am ON am.oid = ic.relam \
                 WHERE ns.nspname = 'public' AND tc.relname = {tbl_lit} \
                   AND NOT ix.indisprimary \
                   AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = ix.indexrelid) \
                 ORDER BY ic.relname;"
            ),
        );
        for line in idx_raw.lines().filter(|l| !l.trim().is_empty()) {
            let p: Vec<&str> = line.split('\t').collect();
            if p.len() >= 6 {
                meta.indexes.push(PgIndex {
                    name: p[0].to_string(),
                    method: p[1].to_string(),
                    unique: p[2] == "t",
                    where_clause: (!p[3].is_empty()).then(|| p[3].to_string()),
                    is_expression: p[4] == "t",
                    columns: parse_pg_array_text(p[5]),
                });
            }
        }

        // RLS enabled check
        let rls_enabled = run_psql(
            conninfo,
            &format!(
                "SELECT relrowsecurity FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 'public' AND c.relname = {tbl_lit};"
            ),
        );
        if rls_enabled.trim() == "t" {
            meta.unsupported_features
                .push("PostgreSQL Row-Level Security (RLS) is enabled; SQL RLS policies are not implemented on RC5".to_string());
        }

        let mut rows = Vec::new();
        if load_rows {
            let json_raw = run_psql(
                conninfo,
                &format!(
                    "SELECT COALESCE(json_agg(t), '[]'::json) FROM (SELECT * FROM \"public\".{tbl_ident}) t;"
                ),
            );
            let arr: Vec<JsonValue> =
                serde_json::from_str(&json_raw).expect("valid json array from postgres");
            rows.reserve(arr.len());
            for obj in arr {
                let map = obj.as_object().expect("row json object");
                let mut row: LogicalRow = BTreeMap::new();
                for col in &columns {
                    let cell = map
                        .get(&col.name)
                        .map(|v| json_to_cell(v, &col.pg_type))
                        .unwrap_or(CellValue::Null);
                    row.insert(col.name.clone(), cell);
                }
                rows.push(row);
            }
        }

        source.add_table_with_metadata(
            PgTable {
                schema: "public".to_string(),
                name: tbl_name.clone(),
                columns,
                has_triggers: trig_cnt > 0,
            },
            meta,
            rows,
        );
    }

    source
}

#[tokio::main]
async fn main() {
    let cli = parse_args();
    std::fs::create_dir_all(&cli.output_dir).expect("create output dir");
    let conninfo = std::env::var("PG_CONNINFO").unwrap_or_default();

    let source = discover_pg_source(&conninfo, !cli.report_only);
    let compat = assess_compatibility(&source).expect("assess compatibility");
    let fingerprint = schema_fingerprint_sha256(&source).expect("schema fingerprint");

    if cli.report_only {
        let planned_ddl = dry_run_convert(&source).unwrap_or_default();
        let table_order = topological_table_order(&source).unwrap_or_default();
        let report = FullMigrationReport {
            execution_mode: "live_pg16_report_only".to_string(),
            source_dialect: SourceDialect::Postgres,
            schema_fingerprint_sha256: fingerprint,
            table_order,
            compatibility: compat.clone(),
            executed_ddl: planned_ddl,
            reconciliation: None,
            notes: vec![
                "Dry-run compatibility report executed strictly read-only against PostgreSQL."
                    .to_string(),
            ],
        };
        let (json_path, md_path) = report.write_to_dir(&cli.output_dir).expect("write report");
        println!(
            "REPORT_WRITTEN status={:?} json={} md={}",
            compat.overall,
            json_path.display(),
            md_path.display()
        );
        if matches!(
            compat.overall,
            varta_migrate::CompatibilityStatus::Incompatible
        ) {
            std::process::exit(2);
        }
        return;
    }

    let cleanup_target = cli.target_dir.is_none();
    let dir = cli.target_dir.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("varta-migrate-live-{}", std::process::id()))
    });
    if cleanup_target {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir).expect("create target dir");

    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.clone(),
        EncryptionKey::from_bytes([0x51u8; 32]),
    )
    .await
    .expect("open varta-core");
    let pass = SecretString::new("migrate-pass".to_string());
    adapter
        .bootstrap_owner("migrator", &pass)
        .expect("bootstrap owner");
    let mut session = adapter
        .open_session(
            Credentials {
                username: "migrator".to_string(),
                password: pass,
            },
            None,
            None,
        )
        .await
        .expect("open session");

    let fault_ref = cli
        .fail_on_batch
        .as_ref()
        .map(|(t, idx)| (t.as_str(), *idx));
    let full = migrate_source_to_engine_full(
        &source,
        &mut session,
        &cli.checkpoint,
        cli.batch_size,
        fault_ref,
        "live_pg16_psql",
    )
    .await
    .expect("live migration to varta_core::Engine");

    let (json_path, md_path) = full.write_to_dir(&cli.output_dir).expect("write reports");
    let rec = full
        .reconciliation
        .as_ref()
        .expect("reconciliation present");
    for t in &rec.tables {
        println!(
            "MIGRATED table={} source_rows={} target_rows={} src_sha256={} tgt_sha256={} matched={}",
            t.table, t.source_rows, t.target_rows, t.source_sha256, t.target_sha256, t.matched
        );
        assert!(t.matched, "reconciliation mismatch on table {}", t.table);
    }
    assert!(rec.passed, "overall reconciliation failed");
    println!(
        "VARTAMIGRATE_LIVE_PASS tables={} sequences={} json={} md={}",
        rec.tables.len(),
        rec.sequences.len(),
        json_path.display(),
        md_path.display()
    );

    let _ = session.logout();
    if cleanup_target {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

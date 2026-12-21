#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::process::Command;

use serde_json::Value as JsonValue;
use varta_engine_adapter::{Credentials, EncryptionKey, ExperimentalEngineAdapter, SecretString};
use varta_migrate::{
    migrate_source_to_engine, CellValue, LogicalRow, PgColumn, PgTable, SyntheticPgSource,
};

fn run_psql(conninfo: &str, sql: &str) -> String {
    let mut cmd = Command::new("psql");
    if !conninfo.is_empty() {
        cmd.arg(conninfo);
    }
    let out = cmd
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn json_to_cell(val: &JsonValue, pg_type: &str) -> CellValue {
    match val {
        JsonValue::Null => CellValue::Null,
        JsonValue::Bool(b) => CellValue::Bool(*b),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                if pg_type.contains("int") || pg_type == "serial" || pg_type == "bigserial" {
                    CellValue::Int(i)
                } else {
                    CellValue::Text(n.to_string())
                }
            } else {
                CellValue::Text(n.to_string())
            }
        }
        JsonValue::String(s) => CellValue::Text(s.clone()),
        other => CellValue::Text(other.to_string()),
    }
}

#[tokio::main]
async fn main() {
    let conninfo = std::env::var("PG_CONNINFO").unwrap_or_default();

    let tables_raw = run_psql(
        &conninfo,
        "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY table_name;",
    );
    let table_names: Vec<String> = tables_raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    assert!(!table_names.is_empty(), "no tables found in public schema");

    let mut source = SyntheticPgSource::new();
    for tbl_name in &table_names {
        let pk_raw = run_psql(
            &conninfo,
            &format!(
                "SELECT kcu.column_name FROM information_schema.table_constraints tc \
                 JOIN information_schema.key_column_usage kcu \
                 ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema \
                 WHERE tc.table_schema = 'public' AND tc.table_name = '{tbl_name}' AND tc.constraint_type = 'PRIMARY KEY';"
            ),
        );
        let pks: HashSet<String> = pk_raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        let cols_raw = run_psql(
            &conninfo,
            &format!(
                "SELECT column_name, udt_name, is_nullable FROM information_schema.columns \
                 WHERE table_schema = 'public' AND table_name = '{tbl_name}' ORDER BY ordinal_position;"
            ),
        );
        let mut columns = Vec::new();
        for line in cols_raw.lines().filter(|l| !l.trim().is_empty()) {
            let parts: Vec<&str> = line.split('\t').collect();
            assert!(parts.len() >= 3, "unexpected column metadata: {line}");
            columns.push(PgColumn {
                name: parts[0].to_string(),
                pg_type: parts[1].to_string(),
                nullable: parts[2] == "YES",
                is_primary_key: pks.contains(parts[0]),
            });
        }

        let json_raw = run_psql(
            &conninfo,
            &format!(
                "SELECT COALESCE(json_agg(t), '[]'::json) FROM (SELECT * FROM \"{tbl_name}\") t;"
            ),
        );
        let arr: Vec<JsonValue> =
            serde_json::from_str(&json_raw).expect("valid json array from postgres");
        let mut rows = Vec::with_capacity(arr.len());
        for obj in arr {
            let map = obj.as_object().expect("row json object");
            let mut row = LogicalRow::new();
            for col in &columns {
                let cell = map
                    .get(&col.name)
                    .map(|v| json_to_cell(v, &col.pg_type))
                    .unwrap_or(CellValue::Null);
                row.insert(col.name.clone(), cell);
            }
            rows.push(row);
        }

        source.add_table(
            PgTable {
                schema: "public".to_string(),
                name: tbl_name.clone(),
                columns,
                has_triggers: false,
            },
            rows,
        );
    }

    let dir = std::env::temp_dir().join(format!("varta-migrate-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.clone(),
        EncryptionKey::from_bytes([0x51u8; 32]),
    )
    .await
    .unwrap();
    let pass = SecretString::new("migrate-pass".to_string());
    adapter.bootstrap_owner("migrator", &pass).unwrap();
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
        .unwrap();

    let report = migrate_source_to_engine(&source, &mut session, 64)
        .await
        .expect("live migration to varta_core::Engine");

    for t in &report.tables {
        println!(
            "MIGRATED table={} source_rows={} target_rows={} source_checksum={} target_checksum={} matched={}",
            t.table, t.source_rows, t.target_rows, t.source_checksum, t.target_checksum, t.matched
        );
        assert!(t.matched, "reconciliation mismatch on table {}", t.table);
    }
    assert!(report.passed, "overall reconciliation failed");
    println!("VARTAMIGRATE_LIVE_PASS tables={}", report.tables.len());

    let _ = session.logout();
    let _ = std::fs::remove_dir_all(&dir);
}

//! Wave 67 Track E: Large-scale live PostgreSQL 16 -> VartaDB migration qualification harness.
//!
//! Exercises strictly synthetic `PI3` (digital signage / room booking) and `beeb.ly` (slug /
//! analytics) datasets at configurable scale (`--rows 100000` / `--rows 1000000`) with bounded
//! `O(1)` streaming memory for cryptographic multiset parity checks, repeatable-read PG16
//! snapshots, fault-injected checkpoint resume, constraint/FK/sequence validation, source
//! mutation detection, fail-closed cutover/rollback drills, and structured JSON telemetry.
//!
//! Zero production data, zero proprietary credentials, zero `unsafe` code.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use varta_engine_adapter::{
    AdapterBudgets, AdapterQueryResult, AdapterSession, Credentials, DiskConfig, DurabilityMode,
    EncryptionKey, EngineConfig, ErrorCode, ExperimentalEngineAdapter, Params, SecretString, Value,
};
use varta_migrate::{
    atomic_write_json_fsync, canonical_row_encoding, execute_cutover, execute_rollback,
    prepare_cutover, quote_pg_ident, quote_pg_literal, CellValue, CutoverState, LogicalRow,
    MigrateError, ReconciliationReport, SequenceReconciliation, TableReconciliation,
};
use varta_security::sha256_hex;
use varta_types::Timestamp;

const EOB_SENTINEL: &str = "__VARTA_SCALE_EOB_7F3A9C__";
const STANDALONE_SEQ_NAME: &str = "beebly_audit_seq";
const STANDALONE_SEQ_EXPECTED_NEXT: i64 = 5010;
const EXIT_SOURCE_MUTATION: i32 = 3;

#[derive(Debug, Clone, Copy)]
enum ColKind {
    BigInt,
    Text,
    Bool,
    Timestamp,
}

#[derive(Debug, Clone, Copy)]
struct ColSpec {
    name: &'static str,
    kind: ColKind,
    nullable: bool,
}

#[derive(Debug, Clone, Copy)]
struct TableSpec {
    name: &'static str,
    columns: &'static [ColSpec],
    create_table_sql: &'static str,
    id_index_sql: &'static str,
}

const PI3_ROOMS_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "room_code",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "display_name",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "floor_num",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "capacity",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "is_active",
        kind: ColKind::Bool,
        nullable: false,
    },
    ColSpec {
        name: "notes",
        kind: ColKind::Text,
        nullable: true,
    },
    ColSpec {
        name: "created_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const PI3_BOOKINGS_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "room_id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "booking_ref",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "attendees",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "is_confirmed",
        kind: ColKind::Bool,
        nullable: false,
    },
    ColSpec {
        name: "screen_label",
        kind: ColKind::Text,
        nullable: true,
    },
    ColSpec {
        name: "starts_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const BEEBLY_LINKS_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "slug",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "target_url",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "is_enabled",
        kind: ColKind::Bool,
        nullable: false,
    },
    ColSpec {
        name: "campaign_tag",
        kind: ColKind::Text,
        nullable: true,
    },
    ColSpec {
        name: "click_limit",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "created_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const BEEBLY_CLICKS_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "link_id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "referrer",
        kind: ColKind::Text,
        nullable: true,
    },
    ColSpec {
        name: "is_bot",
        kind: ColKind::Bool,
        nullable: false,
    },
    ColSpec {
        name: "latency_ms",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "clicked_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const TABLE_SPECS: &[TableSpec] = &[
    TableSpec {
        name: "pi3_rooms",
        columns: PI3_ROOMS_COLS,
        create_table_sql: "CREATE TABLE pi3_rooms (\
            _id TEXT PRIMARY KEY, \
            id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
            room_code TEXT NOT NULL, \
            display_name TEXT NOT NULL, \
            floor_num BIGINT NOT NULL, \
            capacity BIGINT NOT NULL, \
            is_active BOOLEAN NOT NULL, \
            notes TEXT, \
            created_at TIMESTAMP NOT NULL, \
            UNIQUE (id), \
            UNIQUE (room_code), \
            CHECK (floor_num >= 0), \
            CHECK (capacity > 0));",
        id_index_sql: "CREATE UNIQUE INDEX idx_pi3_rooms_id ON pi3_rooms (id);",
    },
    TableSpec {
        name: "pi3_bookings",
        columns: PI3_BOOKINGS_COLS,
        create_table_sql: "CREATE TABLE pi3_bookings (\
            _id TEXT PRIMARY KEY, \
            id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
            room_id BIGINT NOT NULL, \
            booking_ref TEXT NOT NULL, \
            attendees BIGINT NOT NULL, \
            is_confirmed BOOLEAN NOT NULL, \
            screen_label TEXT, \
            starts_at TIMESTAMP NOT NULL, \
            UNIQUE (id), \
            UNIQUE (booking_ref), \
            FOREIGN KEY (room_id) REFERENCES pi3_rooms (id), \
            CHECK (attendees > 0));",
        id_index_sql: "CREATE UNIQUE INDEX idx_pi3_bookings_id ON pi3_bookings (id);",
    },
    TableSpec {
        name: "beebly_links",
        columns: BEEBLY_LINKS_COLS,
        create_table_sql: "CREATE TABLE beebly_links (\
            _id TEXT PRIMARY KEY, \
            id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
            slug TEXT NOT NULL, \
            target_url TEXT NOT NULL, \
            is_enabled BOOLEAN NOT NULL, \
            campaign_tag TEXT, \
            click_limit BIGINT NOT NULL, \
            created_at TIMESTAMP NOT NULL, \
            UNIQUE (id), \
            UNIQUE (slug), \
            CHECK (click_limit >= 0));",
        id_index_sql: "CREATE UNIQUE INDEX idx_beebly_links_id ON beebly_links (id);",
    },
    TableSpec {
        name: "beebly_clicks",
        columns: BEEBLY_CLICKS_COLS,
        create_table_sql: "CREATE TABLE beebly_clicks (\
            _id TEXT PRIMARY KEY, \
            id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
            link_id BIGINT NOT NULL, \
            referrer TEXT, \
            is_bot BOOLEAN NOT NULL, \
            latency_ms BIGINT NOT NULL, \
            clicked_at TIMESTAMP NOT NULL, \
            UNIQUE (id), \
            FOREIGN KEY (link_id) REFERENCES beebly_links (id), \
            CHECK (latency_ms >= 0));",
        id_index_sql: "CREATE UNIQUE INDEX idx_beebly_clicks_id ON beebly_clicks (id);",
    },
];

#[derive(Debug)]
struct CliArgs {
    mode: RunMode,
    rows: usize,
    output_dir: PathBuf,
    checkpoint: PathBuf,
    target_dir: PathBuf,
    batch_size: usize,
    read_chunk_size: usize,
    fail_on_batch: Option<(String, usize)>,
    run_cutover_drill: bool,
    keep_target: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunMode {
    Seed,
    Migrate,
    VerifyMutationDetection,
}

fn parse_args() -> CliArgs {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = RunMode::Migrate;
    let mut rows = 100_000usize;
    let mut output_dir = std::env::temp_dir().join("varta-migrate-scale-out");
    let mut checkpoint: Option<PathBuf> = None;
    let mut target_dir: Option<PathBuf> = None;
    let mut batch_size = 1_000usize;
    let mut read_chunk_size = 10_000usize;
    let mut fail_on_batch: Option<(String, usize)> = None;
    let mut run_cutover_drill = false;
    let mut keep_target = false;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--seed-only" => mode = RunMode::Seed,
            "--verify-mutation-detection" => mode = RunMode::VerifyMutationDetection,
            "--rows" => {
                i += 1;
                rows = parse_row_count(&args[i]);
            }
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
                assert!(batch_size > 0, "--batch-size must be > 0");
            }
            "--read-chunk-size" => {
                i += 1;
                read_chunk_size = args[i].parse().expect("valid --read-chunk-size");
                assert!(
                    (1..=100_000).contains(&read_chunk_size),
                    "--read-chunk-size must be in 1..=100000"
                );
            }
            "--fail-on-batch" => {
                i += 1;
                let (tbl, idx) = args[i]
                    .split_once(':')
                    .expect("--fail-on-batch expects table:index");
                fail_on_batch = Some((tbl.to_string(), idx.parse().expect("valid batch index")));
            }
            "--run-cutover-drill" => run_cutover_drill = true,
            "--keep-target" => keep_target = true,
            other => panic!("unknown argument: {other}"),
        }
        i += 1;
    }

    assert!(rows >= 100, "--rows must be >= 100");
    let checkpoint = checkpoint.unwrap_or_else(|| output_dir.join("scale_checkpoint.json"));
    let target_dir = target_dir.unwrap_or_else(|| output_dir.join("varta_target"));
    CliArgs {
        mode,
        rows,
        output_dir,
        checkpoint,
        target_dir,
        batch_size,
        read_chunk_size,
        fail_on_batch,
        run_cutover_drill,
        keep_target,
    }
}

fn parse_row_count(raw: &str) -> usize {
    let norm = raw.trim().to_ascii_lowercase().replace('_', "");
    match norm.as_str() {
        "100k" => 100_000,
        "1m" => 1_000_000,
        other => other.parse().expect("valid --rows integer or 100k/1m"),
    }
}

#[derive(Debug, Clone, Copy)]
struct RowSplit {
    rooms: usize,
    bookings: usize,
    links: usize,
    clicks: usize,
}

fn compute_row_split(total: usize) -> RowSplit {
    let rooms = (total / 1_000).clamp(10, 1_000);
    let rem = total - rooms;
    let bookings = rem / 4;
    let rem2 = rem - bookings;
    let links = rem2 / 3;
    let clicks = rem2 - links;
    debug_assert_eq!(rooms + bookings + links + clicks, total);
    RowSplit {
        rooms,
        bookings,
        links,
        clicks,
    }
}

/// Persistent single-session `psql` client holding a repeatable-read snapshot across all batches.
struct PsqlSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl PsqlSession {
    fn open(conninfo: &str, repeatable_read: bool) -> Self {
        let mut cmd = Command::new("psql");
        if !conninfo.is_empty() {
            cmd.arg(conninfo);
        }
        let mut child = cmd
            .arg("-X")
            .arg("-Atq")
            .arg("-v")
            .arg("ON_ERROR_STOP=1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to spawn psql");
        let stdin = child.stdin.take().expect("psql stdin");
        let stdout = BufReader::new(child.stdout.take().expect("psql stdout"));
        let mut sess = Self {
            child,
            stdin,
            stdout,
        };
        if repeatable_read {
            let _ = sess.query_raw("BEGIN ISOLATION LEVEL REPEATABLE READ;");
            let _ = sess.query_raw("SET TIME ZONE 'UTC';");
        } else {
            let _ = sess.query_raw("SET TIME ZONE 'UTC';");
        }
        sess
    }

    fn query_raw(&mut self, sql: &str) -> String {
        writeln!(self.stdin, "{sql}").expect("write sql to psql");
        writeln!(self.stdin, "SELECT '{EOB_SENTINEL}';").expect("write sentinel to psql");
        self.stdin.flush().expect("flush psql stdin");
        let mut out = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.stdout.read_line(&mut line).expect("read psql stdout");
            assert!(n > 0, "psql terminated unexpectedly before EOB sentinel");
            if line.trim() == EOB_SENTINEL {
                break;
            }
            out.push_str(&line);
        }
        out
    }
}

impl Drop for PsqlSession {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "ROLLBACK;");
        let _ = writeln!(self.stdin, "\\q");
        let _ = self.stdin.flush();
        let _ = self.child.wait();
    }
}

fn run_psql_oneshot(conninfo: &str, sql: &str) -> String {
    let mut cmd = Command::new("psql");
    if !conninfo.is_empty() {
        cmd.arg(conninfo);
    }
    let out = cmd
        .arg("-X")
        .arg("-Atq")
        .arg("-v")
        .arg("ON_ERROR_STOP=1")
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

/// Constant-memory (`O(1)`, 96 bytes) order-independent, duplicate-sensitive multiset digest.
///
/// Uses two independent domain-separated 256-bit wrapping sums plus a 256-bit XOR and row count,
/// finalized through SHA-256. Identical duplicate rows double in `sum1`/`sum2` and increment
/// `count`, so they never cancel out.
#[derive(Debug, Clone, Default)]
struct MultisetDigest {
    count: u64,
    sum1: [u64; 4],
    sum2: [u64; 4],
    xor1: [u64; 4],
}

impl MultisetDigest {
    fn new() -> Self {
        Self::default()
    }

    fn add_row(&mut self, row: &LogicalRow) {
        let enc = canonical_row_encoding(row);
        let h1 = sha256_bytes(&enc);
        let mut domain2 = Vec::with_capacity(enc.len() + 4);
        domain2.extend_from_slice(b"ms2|");
        domain2.extend_from_slice(&enc);
        let h2 = sha256_bytes(&domain2);

        let w1 = bytes_to_u64x4(&h1);
        let w2 = bytes_to_u64x4(&h2);
        wrapping_add_u256(&mut self.sum1, &w1);
        wrapping_add_u256(&mut self.sum2, &w2);
        for (dst, src) in self.xor1.iter_mut().zip(w1) {
            *dst ^= src;
        }
        self.count = self.count.wrapping_add(1);
    }

    fn finalize_hex(&self) -> String {
        let mut buf = Vec::with_capacity(24 + 8 + 32 * 3);
        buf.extend_from_slice(b"varta-multiset-256-v1|");
        buf.extend_from_slice(&self.count.to_be_bytes());
        for w in self.sum1 {
            buf.extend_from_slice(&w.to_be_bytes());
        }
        for w in self.sum2 {
            buf.extend_from_slice(&w.to_be_bytes());
        }
        for w in self.xor1 {
            buf.extend_from_slice(&w.to_be_bytes());
        }
        sha256_hex(&buf)
    }
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let hex = sha256_hex(data);
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("valid sha256 hex");
    }
    out
}

fn bytes_to_u64x4(bytes: &[u8; 32]) -> [u64; 4] {
    let mut out = [0u64; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        let start = i * 8;
        let chunk: [u8; 8] = bytes[start..start + 8].try_into().expect("8-byte chunk");
        *slot = u64::from_le_bytes(chunk);
    }
    out
}

fn wrapping_add_u256(acc: &mut [u64; 4], rhs: &[u64; 4]) {
    let mut carry = 0u128;
    for (slot, rhs_word) in acc.iter_mut().zip(rhs.iter()) {
        let total = u128::from(*slot) + u128::from(*rhs_word) + carry;
        *slot = total as u64;
        carry = total >> 64;
    }
}

fn run_digest_self_checks() {
    let mut r_null = LogicalRow::new();
    r_null.insert("id".to_string(), CellValue::Int(1));
    r_null.insert("note".to_string(), CellValue::Null);

    let mut r_empty = LogicalRow::new();
    r_empty.insert("id".to_string(), CellValue::Int(1));
    r_empty.insert("note".to_string(), CellValue::Text(String::new()));

    let mut r_str_num = LogicalRow::new();
    r_str_num.insert("id".to_string(), CellValue::Text("1".to_string()));
    r_str_num.insert("note".to_string(), CellValue::Null);

    let mut d_null = MultisetDigest::new();
    d_null.add_row(&r_null);
    let mut d_empty = MultisetDigest::new();
    d_empty.add_row(&r_empty);
    let mut d_str_num = MultisetDigest::new();
    d_str_num.add_row(&r_str_num);
    assert_ne!(
        d_null.finalize_hex(),
        d_empty.finalize_hex(),
        "NULL and empty string must hash differently"
    );
    assert_ne!(
        d_null.finalize_hex(),
        d_str_num.finalize_hex(),
        "Int(1) and Text(\"1\") must hash differently"
    );

    // Order independence check
    let mut d_ab = MultisetDigest::new();
    d_ab.add_row(&r_null);
    d_ab.add_row(&r_empty);
    let mut d_ba = MultisetDigest::new();
    d_ba.add_row(&r_empty);
    d_ba.add_row(&r_null);
    assert_eq!(d_ab.finalize_hex(), d_ba.finalize_hex());

    // Duplicate sensitivity check (two identical rows must NOT cancel out)
    let mut d_zero = MultisetDigest::new();
    let d_zero_hex = d_zero.finalize_hex();
    d_zero.add_row(&r_null);
    d_zero.add_row(&r_null);
    assert_ne!(
        d_zero.finalize_hex(),
        d_zero_hex,
        "duplicate rows must never cancel out"
    );
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TableSnapshotBounds {
    row_count: usize,
    min_id: Option<i64>,
    max_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ScaleTableProgress {
    last_id: i64,
    batches_done: usize,
    rows_committed: usize,
    completed: bool,
    index_built: bool,
    sequence_migrated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ScaleCheckpoint {
    version: u32,
    schema_fingerprint_sha256: String,
    expected_total_rows: usize,
    source_bounds: BTreeMap<String, TableSnapshotBounds>,
    tables: BTreeMap<String, ScaleTableProgress>,
    standalone_sequence_migrated: bool,
}

#[derive(Debug, Clone, Serialize)]
struct TableTelemetry {
    table: String,
    source_rows: usize,
    target_rows: usize,
    batches_migrated: usize,
    source_sha256: String,
    target_sha256: String,
    source_null_text_cells: u64,
    target_null_text_cells: u64,
    source_empty_text_cells: u64,
    target_empty_text_cells: u64,
    matched: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ScaleTelemetryReport {
    schema_suite: &'static str,
    requested_rows: usize,
    actual_total_rows: usize,
    batch_size: usize,
    read_chunk_size: usize,
    resumed_from_checkpoint: bool,
    resumed_from_table: Option<String>,
    resumed_from_last_id: Option<i64>,
    snapshot_isolation_level: String,
    pg_snapshot_id: String,
    schema_fingerprint_sha256: String,
    migrate_ms: u128,
    index_seq_ms: u128,
    reconcile_ms: u128,
    constraints_ms: u128,
    cutover_rollback_ms: u128,
    total_ms: u128,
    migrate_rows_per_sec: f64,
    reconcile_rows_per_sec: f64,
    peak_rss_kib: Option<u64>,
    final_rss_kib: Option<u64>,
    target_disk_bytes: u64,
    constraints_negative_checks_passed: bool,
    sequences_verified: Vec<SequenceReconciliation>,
    cutover_rollback_verified: Option<bool>,
    cutover_final_state: Option<String>,
    tables: Vec<TableTelemetry>,
    passed: bool,
}

fn read_proc_status_kib(key: &str) -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            return rest.split_whitespace().next()?.parse::<u64>().ok();
        }
    }
    None
}

fn dir_bytes(path: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut sum = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            sum += dir_bytes(&p);
        } else if let Ok(m) = entry.metadata() {
            sum += m.len();
        }
    }
    sum
}

fn schema_fingerprint() -> String {
    let mut buf = String::new();
    for spec in TABLE_SPECS {
        buf.push_str(spec.name);
        buf.push(':');
        buf.push_str(spec.create_table_sql);
        buf.push('\n');
    }
    buf.push_str(STANDALONE_SEQ_NAME);
    sha256_hex(buf.as_bytes())
}

fn seed_synthetic_pg16(conninfo: &str, total_rows: usize) {
    let split = compute_row_split(total_rows);
    let t0 = Instant::now();
    let sql = format!(
        "DROP TABLE IF EXISTS public.beebly_clicks, public.beebly_links, \
         public.pi3_bookings, public.pi3_rooms CASCADE;\n\
         DROP SEQUENCE IF EXISTS public.{STANDALONE_SEQ_NAME};\n\
         CREATE SEQUENCE public.{STANDALONE_SEQ_NAME} START WITH 5000 INCREMENT BY 5 MINVALUE 5000 NO CYCLE;\n\
         SELECT nextval('public.{STANDALONE_SEQ_NAME}');\n\
         SELECT nextval('public.{STANDALONE_SEQ_NAME}');\n\
         CREATE TABLE public.pi3_rooms (\n\
           id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
           room_code TEXT NOT NULL UNIQUE,\n\
           display_name TEXT NOT NULL,\n\
           floor_num BIGINT NOT NULL CHECK (floor_num >= 0),\n\
           capacity BIGINT NOT NULL CHECK (capacity > 0),\n\
           is_active BOOLEAN NOT NULL,\n\
           notes TEXT,\n\
           created_at TIMESTAMPTZ NOT NULL\n\
         );\n\
         CREATE TABLE public.pi3_bookings (\n\
           id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
           room_id BIGINT NOT NULL REFERENCES public.pi3_rooms (id),\n\
           booking_ref TEXT NOT NULL UNIQUE,\n\
           attendees BIGINT NOT NULL CHECK (attendees > 0),\n\
           is_confirmed BOOLEAN NOT NULL,\n\
           screen_label TEXT,\n\
           starts_at TIMESTAMPTZ NOT NULL\n\
         );\n\
         CREATE TABLE public.beebly_links (\n\
           id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
           slug TEXT NOT NULL UNIQUE,\n\
           target_url TEXT NOT NULL,\n\
           is_enabled BOOLEAN NOT NULL,\n\
           campaign_tag TEXT,\n\
           click_limit BIGINT NOT NULL CHECK (click_limit >= 0),\n\
           created_at TIMESTAMPTZ NOT NULL\n\
         );\n\
         CREATE TABLE public.beebly_clicks (\n\
           id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
           link_id BIGINT NOT NULL REFERENCES public.beebly_links (id),\n\
           referrer TEXT,\n\
           is_bot BOOLEAN NOT NULL,\n\
           latency_ms BIGINT NOT NULL CHECK (latency_ms >= 0),\n\
           clicked_at TIMESTAMPTZ NOT NULL\n\
         );\n\
         INSERT INTO public.pi3_rooms \
           (id, room_code, display_name, floor_num, capacity, is_active, notes, created_at)\n\
         SELECT g, 'ROOM-' || lpad(g::text, 6, '0'), 'Synthetic Room ' || g::text,\n\
                g % 12, (g % 50) + 1, (g % 2 = 0),\n\
                CASE WHEN g % 3 = 0 THEN NULL WHEN g % 3 = 1 THEN '' ELSE 'note-' || g::text END,\n\
                '2026-01-01T00:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
         FROM generate_series(1, {rooms}) AS g;\n\
         INSERT INTO public.pi3_bookings \
           (id, room_id, booking_ref, attendees, is_confirmed, screen_label, starts_at)\n\
         SELECT g, ((g - 1) % {rooms}) + 1, 'BKG-' || lpad(g::text, 8, '0'),\n\
                (g % 20) + 1, (g % 3 <> 0),\n\
                CASE WHEN g % 4 = 0 THEN NULL WHEN g % 4 = 1 THEN '' ELSE 'screen-' || (g % 99)::text END,\n\
                '2026-02-01T00:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
         FROM generate_series(1, {bookings}) AS g;\n\
         INSERT INTO public.beebly_links \
           (id, slug, target_url, is_enabled, campaign_tag, click_limit, created_at)\n\
         SELECT g, 'syn-' || lpad(g::text, 8, '0'),\n\
                'https://synthetic.example/dest/' || g::text, (g % 10 <> 0),\n\
                CASE WHEN g % 5 = 0 THEN NULL WHEN g % 5 = 1 THEN '' ELSE 'cmp-' || (g % 25)::text END,\n\
                (g % 10000),\n\
                '2026-03-01T00:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
         FROM generate_series(1, {links}) AS g;\n\
         INSERT INTO public.beebly_clicks \
           (id, link_id, referrer, is_bot, latency_ms, clicked_at)\n\
         SELECT g, ((g - 1) % {links}) + 1,\n\
                CASE WHEN g % 3 = 0 THEN NULL WHEN g % 3 = 1 THEN '' ELSE 'https://ref.example/' || (g % 50)::text END,\n\
                (g % 5 = 0), (g % 5000),\n\
                '2026-04-01T00:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
         FROM generate_series(1, {clicks}) AS g;\n\
         SELECT setval(pg_get_serial_sequence('public.pi3_rooms', 'id'), {rooms});\n\
         SELECT setval(pg_get_serial_sequence('public.pi3_bookings', 'id'), {bookings});\n\
         SELECT setval(pg_get_serial_sequence('public.beebly_links', 'id'), {links});\n\
         SELECT setval(pg_get_serial_sequence('public.beebly_clicks', 'id'), {clicks});\n\
         ANALYZE public.pi3_rooms, public.pi3_bookings, public.beebly_links, public.beebly_clicks;",
        rooms = split.rooms,
        bookings = split.bookings,
        links = split.links,
        clicks = split.clicks
    );
    let _ = run_psql_oneshot(conninfo, &sql);
    println!(
        "SEED_PASS total_rows={} rooms={} bookings={} links={} clicks={} elapsed_ms={}",
        total_rows,
        split.rooms,
        split.bookings,
        split.links,
        split.clicks,
        t0.elapsed().as_millis()
    );
}

fn query_table_bounds(psql: &mut PsqlSession, table: &str) -> TableSnapshotBounds {
    let ident = quote_pg_ident(table);
    let raw = psql.query_raw(&format!(
        "SELECT count(*), COALESCE(min(id)::text, ''), COALESCE(max(id)::text, '') \
         FROM public.{ident};"
    ));
    let parts: Vec<&str> = raw.trim().split('|').collect();
    assert!(parts.len() >= 3, "unexpected bounds row for {table}: {raw}");
    TableSnapshotBounds {
        row_count: parts[0].parse().expect("valid count"),
        min_id: (!parts[1].is_empty()).then(|| parts[1].parse().expect("valid min_id")),
        max_id: (!parts[2].is_empty()).then(|| parts[2].parse().expect("valid max_id")),
    }
}

fn capture_all_bounds(psql: &mut PsqlSession) -> BTreeMap<String, TableSnapshotBounds> {
    let mut map = BTreeMap::new();
    for spec in TABLE_SPECS {
        map.insert(spec.name.to_string(), query_table_bounds(psql, spec.name));
    }
    map
}

fn verify_mutation_detection(conninfo: &str, expected_rows: usize) {
    let mut snap = PsqlSession::open(conninfo, true);
    let iso = snap.query_raw("SHOW transaction_isolation;");
    assert_eq!(iso.trim(), "repeatable read");
    let before = capture_all_bounds(&mut snap);
    let pre_clicks = before["beebly_clicks"].row_count;
    let total: usize = before.values().map(|b| b.row_count).sum();
    assert_eq!(
        total, expected_rows,
        "unexpected pre-mutation row count: {total} != {expected_rows}"
    );
    let sentinel_id = before["beebly_clicks"].max_id.unwrap_or(0) + 900_000;

    // Mutate source on a separate connection while repeatable-read snapshot stays open.
    run_psql_oneshot(
        conninfo,
        &format!(
            "INSERT INTO public.beebly_clicks (id, link_id, referrer, is_bot, latency_ms, clicked_at) \
             VALUES ({sentinel_id}, 1, 'mutation-probe', false, 1, '2026-05-01T00:00:00Z');"
        ),
    );

    // 1. Open repeatable-read snapshot MUST still see pre-mutation count (snapshot isolation!).
    let during = query_table_bounds(&mut snap, "beebly_clicks");
    assert_eq!(
        during.row_count, pre_clicks,
        "repeatable-read snapshot leaked concurrent mutation!"
    );

    // 2. Fresh connection checking against saved checkpoint bounds MUST detect the mutation!
    let mut fresh = PsqlSession::open(conninfo, true);
    let after = capture_all_bounds(&mut fresh);
    let drift_detected = after["beebly_clicks"].row_count != before["beebly_clicks"].row_count
        || after["beebly_clicks"].max_id != before["beebly_clicks"].max_id;
    drop(fresh);
    drop(snap);

    // Always clean up synthetic sentinel row and restore identity sequence.
    let max_orig = before["beebly_clicks"].max_id.unwrap_or(1);
    run_psql_oneshot(
        conninfo,
        &format!(
            "DELETE FROM public.beebly_clicks WHERE id = {sentinel_id};\n\
             SELECT setval(pg_get_serial_sequence('public.beebly_clicks', 'id'), {max_orig});"
        ),
    );
    assert!(
        drift_detected,
        "source mutation detection failed to flag synthetic row insert"
    );
    println!(
        "MUTATION_DETECTION_PASS snapshot_isolated=true drift_detected=true sentinel_id={sentinel_id}"
    );
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

fn format_timestamp_utc(ts: Timestamp) -> String {
    let total_nanos = ts.as_nanos();
    let total_secs = total_nanos.div_euclid(1_000_000_000);
    let sub_nanos = total_nanos.rem_euclid(1_000_000_000) as u32;
    let days = total_secs.div_euclid(86_400);
    let sec_of_day = total_secs.rem_euclid(86_400) as u32;
    let hour = sec_of_day / 3600;
    let min = (sec_of_day % 3600) / 60;
    let sec = sec_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    if sub_nanos == 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
    } else {
        let frac = format!("{sub_nanos:09}");
        let trimmed = frac.trim_end_matches('0');
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{trimmed}Z")
    }
}

fn json_to_value(v: &JsonValue, kind: ColKind) -> Value {
    if v.is_null() {
        return Value::Null;
    }
    match kind {
        ColKind::BigInt => Value::Int(v.as_i64().expect("bigint json")),
        ColKind::Bool => Value::Bool(v.as_bool().expect("bool json")),
        ColKind::Text => Value::String(v.as_str().expect("text json").to_string()),
        ColKind::Timestamp => {
            let s = v.as_str().expect("timestamp json");
            let ts = Timestamp::parse_rfc3339(s).expect("valid rfc3339 timestamp");
            Value::Timestamp(ts)
        }
    }
}

fn value_to_canonical_cell(v: &Value) -> CellValue {
    match v {
        Value::Null => CellValue::Null,
        Value::Bool(b) => CellValue::Bool(*b),
        Value::Int(i) => CellValue::Int(*i),
        Value::String(s) => CellValue::Text(s.clone()),
        Value::Timestamp(ts) => CellValue::Timestamp(format_timestamp_utc(*ts)),
        other => panic!("unexpected value variant in synthetic scale schema: {other:?}"),
    }
}

fn fetch_pg_batch(
    psql: &mut PsqlSession,
    spec: &TableSpec,
    last_id: i64,
    limit: usize,
) -> Vec<JsonValue> {
    let ident = quote_pg_ident(spec.name);
    let col_list: String = spec
        .columns
        .iter()
        .map(|c| quote_pg_ident(c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let raw = psql.query_raw(&format!(
        "SELECT COALESCE(json_agg(t), '[]'::json) \
         FROM (SELECT {col_list} FROM public.{ident} \
               WHERE id > {last_id} ORDER BY id ASC LIMIT {limit}) t;"
    ));
    serde_json::from_str::<Vec<JsonValue>>(raw.trim()).expect("valid json array batch from pg16")
}

#[allow(clippy::field_reassign_with_default)]
fn open_scale_adapter(target_dir: &Path) -> EngineConfig {
    let mut cfg = EngineConfig::default();
    cfg.durability = DurabilityMode::Disk {
        data_dir: target_dir.to_path_buf(),
        disk_config: DiskConfig {
            encryption_key: Some(EncryptionKey::from_bytes([0x67u8; 32])),
            max_frame_bytes: 256 * 1024 * 1024,
            ..DiskConfig::default()
        },
    };
    cfg.lifecycle_config.auto_maintenance = true;
    cfg.lifecycle_config.maintenance_interval_ms = 500;
    cfg.lifecycle_config.checkpoint_wal_bytes_threshold = 32 * 1024 * 1024;
    cfg.exec_limits.max_result_rows = 100_000;
    cfg
}

async fn ensure_schema(session: &mut AdapterSession) {
    for spec in TABLE_SPECS {
        match session
            .execute_sql(spec.create_table_sql, Params::new())
            .await
        {
            Ok(_) => {}
            Err(e) if e.error_code() == ErrorCode::AlreadyExists => {}
            Err(e) => panic!("CREATE TABLE {} failed: {e}", spec.name),
        }
    }
}

async fn insert_batch(session: &mut AdapterSession, spec: &TableSpec, rows: &[JsonValue]) -> i64 {
    let col_names: Vec<&str> = std::iter::once("_id")
        .chain(spec.columns.iter().map(|c| c.name))
        .collect();
    let placeholders: Vec<String> = (1..=col_names.len()).map(|n| format!("${n}")).collect();
    let insert_sql = format!(
        "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT (_id) DO NOTHING;",
        spec.name,
        col_names.join(", "),
        placeholders.join(", ")
    );

    session.begin(None).expect("begin batch txn");
    let mut max_id = 0i64;
    for row in rows {
        let obj = row.as_object().expect("json row object");
        let id = obj["id"].as_i64().expect("row id");
        if id > max_id {
            max_id = id;
        }
        let mut params = Params::new();
        params.insert(
            "1".to_string(),
            Value::String(format!("pk:{}:{id}", spec.name)),
        );
        for (idx, col) in spec.columns.iter().enumerate() {
            let jv = obj.get(col.name).unwrap_or(&JsonValue::Null);
            let val = json_to_value(jv, col.kind);
            if !col.nullable && matches!(val, Value::Null) {
                let _ = session.rollback();
                panic!("unexpected NULL on non-null {}.{}", spec.name, col.name);
            }
            params.insert((idx + 2).to_string(), val);
        }
        if let Err(e) = session.execute_sql(&insert_sql, params).await {
            let _ = session.rollback();
            panic!("insert failed on {} id={id}: {e}", spec.name);
        }
    }
    session.commit().await.expect("commit batch txn");
    max_id
}

fn pg_standalone_seq_last(psql: &mut PsqlSession) -> i64 {
    let seq_lit = quote_pg_literal(STANDALONE_SEQ_NAME);
    let raw = psql.query_raw(&format!(
        "SELECT COALESCE(last_value::text, '') FROM pg_sequences \
         WHERE schemaname = 'public' AND sequencename = {seq_lit};"
    ));
    raw.trim()
        .parse::<i64>()
        .expect("standalone sequence last_value")
}

async fn recreate_sequence(session: &mut AdapterSession, name: &str, start: i64, inc: i64) {
    session
        .execute_sql(&format!("DROP SEQUENCE IF EXISTS {name};"), Params::new())
        .await
        .expect("drop seq");
    session
        .execute_sql(
            &format!(
                "CREATE SEQUENCE {name} START WITH {start} INCREMENT BY {inc} \
                 MINVALUE 1 NO CYCLE;"
            ),
            Params::new(),
        )
        .await
        .expect("create seq");
}

#[derive(Debug, Default)]
struct StreamStats {
    rows: usize,
    null_text_cells: u64,
    empty_text_cells: u64,
    digest: MultisetDigest,
}

fn record_row_stats(stats: &mut StreamStats, spec: &TableSpec, row: &LogicalRow) {
    for col in spec.columns {
        if matches!(col.kind, ColKind::Text) {
            match row.get(col.name) {
                Some(CellValue::Null) => stats.null_text_cells += 1,
                Some(CellValue::Text(s)) if s.is_empty() => stats.empty_text_cells += 1,
                _ => {}
            }
        }
    }
    stats.digest.add_row(row);
    stats.rows += 1;
}

fn stream_pg_table_stats(
    psql: &mut PsqlSession,
    spec: &TableSpec,
    chunk_size: usize,
) -> StreamStats {
    let mut stats = StreamStats::default();
    let mut last_id = 0i64;
    loop {
        let batch = fetch_pg_batch(psql, spec, last_id, chunk_size);
        if batch.is_empty() {
            break;
        }
        for row in &batch {
            let obj = row.as_object().expect("json object");
            let id = obj["id"].as_i64().expect("id");
            if id > last_id {
                last_id = id;
            }
            let mut lr = LogicalRow::new();
            for col in spec.columns {
                let jv = obj.get(col.name).unwrap_or(&JsonValue::Null);
                let val = json_to_value(jv, col.kind);
                lr.insert(col.name.to_string(), value_to_canonical_cell(&val));
            }
            record_row_stats(&mut stats, spec, &lr);
        }
    }
    stats
}

async fn stream_varta_table_stats(
    session: &mut AdapterSession,
    spec: &TableSpec,
    chunk_size: usize,
) -> StreamStats {
    let col_list: String = spec
        .columns
        .iter()
        .map(|c| c.name)
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {col_list} FROM {} WHERE id > $1 ORDER BY id ASC LIMIT {chunk_size};",
        spec.name
    );
    let mut stats = StreamStats::default();
    let mut last_id = 0i64;
    loop {
        let mut params = Params::new();
        params.insert("1".to_string(), Value::Int(last_id));
        let res = session
            .execute_sql(&sql, params)
            .await
            .expect("chunked target select");
        let rows = match res {
            AdapterQueryResult::Rows { rows, .. } => rows,
            other => panic!("expected rows from {}, got {other:?}", spec.name),
        };
        if rows.is_empty() {
            break;
        }
        for r in &rows {
            if let Some(Value::Int(id)) = r.get("id") {
                if *id > last_id {
                    last_id = *id;
                }
            }
            let mut lr = LogicalRow::new();
            for col in spec.columns {
                let v = r.get(col.name).unwrap_or(&Value::Null);
                lr.insert(col.name.to_string(), value_to_canonical_cell(v));
            }
            record_row_stats(&mut stats, spec, &lr);
        }
    }
    stats
}

async fn run_negative_constraint_probes(session: &mut AdapterSession) {
    // 1. UNIQUE violation on beebly_links.slug
    let mut p_uq = Params::new();
    p_uq.insert("1".to_string(), Value::String("probe-uq".to_string()));
    p_uq.insert("2".to_string(), Value::Int(999_999_901));
    p_uq.insert("3".to_string(), Value::String("syn-00000001".to_string()));
    p_uq.insert(
        "4".to_string(),
        Value::String("https://probe.example".to_string()),
    );
    p_uq.insert("5".to_string(), Value::Bool(true));
    p_uq.insert("6".to_string(), Value::Int(1));
    p_uq.insert(
        "7".to_string(),
        Value::Timestamp(Timestamp::parse_rfc3339("2026-06-01T00:00:00Z").unwrap()),
    );
    assert!(
        session
            .execute_sql(
                "INSERT INTO beebly_links \
                 (_id, id, slug, target_url, is_enabled, click_limit, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7);",
                p_uq,
            )
            .await
            .is_err(),
        "UNIQUE violation on slug must fail"
    );

    // 2. CHECK violation on pi3_rooms.capacity (0 violates > 0)
    let mut p_chk = Params::new();
    p_chk.insert("1".to_string(), Value::String("probe-chk".to_string()));
    p_chk.insert("2".to_string(), Value::Int(999_999_902));
    p_chk.insert("3".to_string(), Value::String("ROOM-PROBE-0".to_string()));
    p_chk.insert("4".to_string(), Value::String("Bad Cap".to_string()));
    p_chk.insert("5".to_string(), Value::Int(1));
    p_chk.insert("6".to_string(), Value::Int(0));
    p_chk.insert("7".to_string(), Value::Bool(true));
    p_chk.insert(
        "8".to_string(),
        Value::Timestamp(Timestamp::parse_rfc3339("2026-06-01T00:00:00Z").unwrap()),
    );
    assert!(
        session
            .execute_sql(
                "INSERT INTO pi3_rooms \
                 (_id, id, room_code, display_name, floor_num, capacity, is_active, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8);",
                p_chk,
            )
            .await
            .is_err(),
        "CHECK (capacity > 0) violation must fail"
    );

    // 3. FOREIGN KEY violation on pi3_bookings.room_id
    let mut p_fk1 = Params::new();
    p_fk1.insert("1".to_string(), Value::String("probe-fk1".to_string()));
    p_fk1.insert("2".to_string(), Value::Int(999_999_903));
    p_fk1.insert("3".to_string(), Value::Int(999_999_999));
    p_fk1.insert("4".to_string(), Value::String("BKG-PROBE-FK".to_string()));
    p_fk1.insert("5".to_string(), Value::Int(1));
    p_fk1.insert("6".to_string(), Value::Bool(true));
    p_fk1.insert(
        "7".to_string(),
        Value::Timestamp(Timestamp::parse_rfc3339("2026-06-01T00:00:00Z").unwrap()),
    );
    assert!(
        session
            .execute_sql(
                "INSERT INTO pi3_bookings \
                 (_id, id, room_id, booking_ref, attendees, is_confirmed, starts_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7);",
                p_fk1,
            )
            .await
            .is_err(),
        "FOREIGN KEY violation on pi3_bookings.room_id must fail"
    );

    // 4. FOREIGN KEY violation on beebly_clicks.link_id
    let mut p_fk2 = Params::new();
    p_fk2.insert("1".to_string(), Value::String("probe-fk2".to_string()));
    p_fk2.insert("2".to_string(), Value::Int(999_999_904));
    p_fk2.insert("3".to_string(), Value::Int(999_999_999));
    p_fk2.insert("4".to_string(), Value::Bool(false));
    p_fk2.insert("5".to_string(), Value::Int(10));
    p_fk2.insert(
        "6".to_string(),
        Value::Timestamp(Timestamp::parse_rfc3339("2026-06-01T00:00:00Z").unwrap()),
    );
    assert!(
        session
            .execute_sql(
                "INSERT INTO beebly_clicks \
                 (_id, id, link_id, is_bot, latency_ms, clicked_at) \
                 VALUES ($1, $2, $3, $4, $5, $6);",
                p_fk2,
            )
            .await
            .is_err(),
        "FOREIGN KEY violation on beebly_clicks.link_id must fail"
    );

    // 5. NOT NULL violation on beebly_links.target_url
    let mut p_nn = Params::new();
    p_nn.insert("1".to_string(), Value::String("probe-nn".to_string()));
    p_nn.insert("2".to_string(), Value::Int(999_999_905));
    p_nn.insert("3".to_string(), Value::String("syn-probe-nn".to_string()));
    p_nn.insert("4".to_string(), Value::Null);
    p_nn.insert("5".to_string(), Value::Bool(true));
    p_nn.insert("6".to_string(), Value::Int(1));
    p_nn.insert(
        "7".to_string(),
        Value::Timestamp(Timestamp::parse_rfc3339("2026-06-01T00:00:00Z").unwrap()),
    );
    assert!(
        session
            .execute_sql(
                "INSERT INTO beebly_links \
                 (_id, id, slug, target_url, is_enabled, click_limit, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7);",
                p_nn,
            )
            .await
            .is_err(),
        "NOT NULL violation on beebly_links.target_url must fail"
    );
}

async fn verify_standalone_sequence(session: &mut AdapterSession) {
    let res = session
        .execute_sql(
            &format!("SELECT nextval('{STANDALONE_SEQ_NAME}');"),
            Params::new(),
        )
        .await
        .expect("nextval standalone seq");
    match res {
        AdapterQueryResult::Rows { rows, .. } => {
            let val = rows[0].values().next().expect("seq value");
            assert_eq!(
                val,
                &Value::Int(STANDALONE_SEQ_EXPECTED_NEXT),
                "standalone sequence nextval mismatch"
            );
        }
        other => panic!("unexpected sequence query output: {other:?}"),
    }
}

async fn run_cutover_and_rollback_drill(
    cli: &CliArgs,
    session: &mut AdapterSession,
    source_bounds: &BTreeMap<String, TableSnapshotBounds>,
    pre_recon: &ReconciliationReport,
) -> (bool, String) {
    let backup_dir = cli.output_dir.join("pre_cutover_backup");
    let manifest_path = cli.output_dir.join("cutover_manifest.json");
    let prepared = prepare_cutover(
        "w67-scale-cutover-drill",
        "pg://synthetic-pg16.local/scale",
        "vartadb://scale-target.local/db",
        &cli.checkpoint,
        &backup_dir,
        &manifest_path,
        pre_recon,
    )
    .expect("prepare_cutover");
    assert_eq!(prepared.state, CutoverState::Prepared);

    let active = execute_cutover(&manifest_path).expect("execute_cutover");
    assert_eq!(active.state, CutoverState::CutoverActive);

    // Post-cutover identity inserts on pi3_rooms & beebly_links (omit id & _id).
    let expected_room_id = source_bounds["pi3_rooms"].max_id.unwrap_or(0) + 1;
    let mut pr = Params::new();
    pr.insert(
        "1".to_string(),
        Value::String("ROOM-POST-CUTOVER".to_string()),
    );
    pr.insert("2".to_string(), Value::String("Post Cutover".to_string()));
    pr.insert("3".to_string(), Value::Int(1));
    pr.insert("4".to_string(), Value::Int(12));
    pr.insert("5".to_string(), Value::Bool(true));
    pr.insert(
        "6".to_string(),
        Value::Timestamp(Timestamp::parse_rfc3339("2026-07-01T00:00:00Z").unwrap()),
    );
    session
        .execute_sql(
            "INSERT INTO pi3_rooms \
             (room_code, display_name, floor_num, capacity, is_active, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6);",
            pr,
        )
        .await
        .expect("post-cutover pi3_rooms identity insert");
    let r_out = session
        .execute_sql(
            "SELECT id FROM pi3_rooms WHERE room_code = 'ROOM-POST-CUTOVER';",
            Params::new(),
        )
        .await
        .expect("read post-cutover room");
    match r_out {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("id"), Some(&Value::Int(expected_room_id)));
        }
        other => panic!("unexpected room result: {other:?}"),
    }

    let expected_link_id = source_bounds["beebly_links"].max_id.unwrap_or(0) + 1;
    let mut pl = Params::new();
    pl.insert(
        "1".to_string(),
        Value::String("syn-post-cutover".to_string()),
    );
    pl.insert(
        "2".to_string(),
        Value::String("https://synthetic.example/post".to_string()),
    );
    pl.insert("3".to_string(), Value::Bool(true));
    pl.insert("4".to_string(), Value::Int(100));
    pl.insert(
        "5".to_string(),
        Value::Timestamp(Timestamp::parse_rfc3339("2026-07-01T00:00:00Z").unwrap()),
    );
    session
        .execute_sql(
            "INSERT INTO beebly_links \
             (slug, target_url, is_enabled, click_limit, created_at) \
             VALUES ($1, $2, $3, $4, $5);",
            pl,
        )
        .await
        .expect("post-cutover beebly_links identity insert");
    let l_out = session
        .execute_sql(
            "SELECT id FROM beebly_links WHERE slug = 'syn-post-cutover';",
            Params::new(),
        )
        .await
        .expect("read post-cutover link");
    match l_out {
        AdapterQueryResult::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get("id"), Some(&Value::Int(expected_link_id)));
        }
        other => panic!("unexpected link result: {other:?}"),
    }

    // Build post-cutover reconciliation snapshot (source untouched, +1 target row on 2 tables).
    let mut post_recon = pre_recon.clone();
    post_recon.passed = false;
    for t in &mut post_recon.tables {
        if t.table == "pi3_rooms" || t.table == "beebly_links" {
            t.target_rows += 1;
            t.extra_rows = 1;
            t.target_sha256 = sha256_hex(format!("post-cutover:{}", t.table).as_bytes());
            t.matched = false;
        }
    }

    // Negative rollback check: tampered source checksum must fail closed.
    let mut tampered = post_recon.clone();
    tampered.tables[0].source_sha256 = "0".repeat(64);
    assert!(matches!(
        execute_rollback(&manifest_path, &tampered, "must fail"),
        Err(MigrateError::Cutover(_))
    ));

    // Positive rollback drill against untouched source.
    let rolled = execute_rollback(
        &manifest_path,
        &post_recon,
        "wave67 synthetic rollback verification",
    )
    .expect("execute_rollback");
    assert_eq!(rolled.state, CutoverState::RolledBack);
    assert_eq!(
        rolled.active_write_endpoint,
        "pg://synthetic-pg16.local/scale"
    );
    assert!(rolled.source_verified_untouched_on_rollback);
    assert_eq!(rolled.post_cutover_delta_tables.get("pi3_rooms"), Some(&1));
    assert_eq!(
        rolled.post_cutover_delta_tables.get("beebly_links"),
        Some(&1)
    );
    (true, format!("{:?}", rolled.state))
}

fn load_or_new_checkpoint(path: &Path) -> (ScaleCheckpoint, bool) {
    if path.exists() {
        let bytes = std::fs::read(path).expect("read checkpoint");
        let ckpt: ScaleCheckpoint = serde_json::from_slice(&bytes).expect("parse checkpoint");
        (ckpt, true)
    } else {
        (
            ScaleCheckpoint {
                version: 1,
                ..ScaleCheckpoint::default()
            },
            false,
        )
    }
}

fn check_snapshot_bounds_match(
    saved: &BTreeMap<String, TableSnapshotBounds>,
    current: &BTreeMap<String, TableSnapshotBounds>,
) -> Result<(), String> {
    if saved.len() != current.len() {
        return Err("table set changed between runs".to_string());
    }
    for (tbl, sb) in saved {
        let Some(cb) = current.get(tbl) else {
            return Err(format!("missing table '{tbl}' on resume"));
        };
        if sb.row_count != cb.row_count || sb.min_id != cb.min_id || sb.max_id != cb.max_id {
            return Err(format!(
                "source mutation detected on '{tbl}': saved={sb:?}, current={cb:?}"
            ));
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    run_digest_self_checks();
    let cli = parse_args();
    std::fs::create_dir_all(&cli.output_dir).expect("create output dir");
    let conninfo = std::env::var("PG_CONNINFO").unwrap_or_default();

    match cli.mode {
        RunMode::Seed => {
            seed_synthetic_pg16(&conninfo, cli.rows);
            return;
        }
        RunMode::VerifyMutationDetection => {
            verify_mutation_detection(&conninfo, cli.rows);
            return;
        }
        RunMode::Migrate => {}
    }

    let t_total = Instant::now();
    std::fs::create_dir_all(&cli.target_dir).expect("create target dir");
    let mut psql = PsqlSession::open(&conninfo, true);
    let iso = psql
        .query_raw("SHOW transaction_isolation;")
        .trim()
        .to_string();
    assert_eq!(iso, "repeatable read", "expected repeatable read snapshot");
    let snap_id = psql
        .query_raw("SELECT pg_current_snapshot()::text;")
        .trim()
        .to_string();
    let current_bounds = capture_all_bounds(&mut psql);
    let actual_total_rows: usize = current_bounds.values().map(|b| b.row_count).sum();
    let fp = schema_fingerprint();

    let (mut ckpt, resumed_from_checkpoint) = load_or_new_checkpoint(&cli.checkpoint);
    let mut resumed_from_table: Option<String> = None;
    let mut resumed_from_last_id: Option<i64> = None;
    if resumed_from_checkpoint {
        assert_eq!(
            ckpt.schema_fingerprint_sha256, fp,
            "checkpoint schema fingerprint mismatch"
        );
        if let Err(msg) = check_snapshot_bounds_match(&ckpt.source_bounds, &current_bounds) {
            eprintln!("SOURCE_MUTATION_DETECTED: {msg}");
            std::process::exit(EXIT_SOURCE_MUTATION);
        }
        for spec in TABLE_SPECS {
            if let Some(p) = ckpt.tables.get(spec.name) {
                if !p.completed && p.last_id > 0 {
                    resumed_from_table = Some(spec.name.to_string());
                    resumed_from_last_id = Some(p.last_id);
                    break;
                }
            }
        }
    } else {
        ckpt.schema_fingerprint_sha256 = fp.clone();
        ckpt.expected_total_rows = actual_total_rows;
        ckpt.source_bounds = current_bounds.clone();
        atomic_write_json_fsync(&cli.checkpoint, &ckpt).expect("save initial checkpoint");
    }

    let engine_cfg = open_scale_adapter(&cli.target_dir);
    let budgets = AdapterBudgets {
        max_rows: 100_000,
        query_timeout: Duration::from_secs(120),
        ..AdapterBudgets::default()
    };
    let adapter = ExperimentalEngineAdapter::open(engine_cfg, budgets)
        .await
        .expect("open encrypted varta-core");
    let pass = SecretString::new("scale-mig-pass".to_string());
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

    ensure_schema(&mut session).await;

    // 1. Batched keyset migration inside repeatable-read snapshot.
    let t_mig = Instant::now();
    let mut rows_migrated_this_run = 0usize;
    for spec in TABLE_SPECS {
        let mut prog = ckpt.tables.get(spec.name).cloned().unwrap_or_default();
        if prog.completed {
            continue;
        }
        loop {
            if let Some((ftbl, fidx)) = cli.fail_on_batch.as_ref() {
                if ftbl == spec.name && *fidx == prog.batches_done {
                    let _ = adapter.engine().checkpoint().await;
                    let _ = session.logout();
                    adapter.engine().shutdown_and_wait().await;
                    drop(psql);
                    eprintln!(
                        "SimulatedFault table={} batch_index={} last_id={}",
                        spec.name, prog.batches_done, prog.last_id
                    );
                    std::process::exit(10);
                }
            }
            let batch = fetch_pg_batch(&mut psql, spec, prog.last_id, cli.batch_size);
            if batch.is_empty() {
                prog.completed = true;
                ckpt.tables.insert(spec.name.to_string(), prog.clone());
                atomic_write_json_fsync(&cli.checkpoint, &ckpt).expect("save table complete ckpt");
                break;
            }
            let batch_len = batch.len();
            let max_id = insert_batch(&mut session, spec, &batch).await;
            prog.last_id = max_id;
            prog.batches_done += 1;
            prog.rows_committed += batch_len;
            rows_migrated_this_run += batch_len;
            ckpt.tables.insert(spec.name.to_string(), prog.clone());
            atomic_write_json_fsync(&cli.checkpoint, &ckpt).expect("save batch checkpoint");
        }
        println!(
            "TABLE_LOADED table={} rows_committed={} batches={}",
            spec.name, prog.rows_committed, prog.batches_done
        );
    }
    let migrate_ms = t_mig.elapsed().as_millis();

    // 2. Post-load unique `id` indexes & sequence reconciliation.
    let t_idx_seq = Instant::now();
    let mut seq_reports = Vec::new();
    for spec in TABLE_SPECS {
        let prog = ckpt.tables.entry(spec.name.to_string()).or_default();
        if !prog.index_built {
            match session.execute_sql(spec.id_index_sql, Params::new()).await {
                Ok(_) => {}
                Err(e) if e.error_code() == ErrorCode::AlreadyExists => {}
                Err(e) => panic!("CREATE INDEX {} failed: {e}", spec.name),
            }
            prog.index_built = true;
        }
        let max_id = current_bounds[spec.name].max_id;
        let expected_next = max_id.unwrap_or(0) + 1;
        let seq_name = format!("{}_id_seq", spec.name);
        if !prog.sequence_migrated {
            recreate_sequence(&mut session, &seq_name, expected_next, 1).await;
            prog.sequence_migrated = true;
        }
        seq_reports.push(SequenceReconciliation {
            sequence_name: seq_name,
            table: Some(spec.name.to_string()),
            column: Some("id".to_string()),
            expected_next,
            increment_by: 1,
            target_max_value: max_id,
            migrated: true,
            collision_free: max_id.is_none_or(|m| expected_next > m),
        });
    }
    if !ckpt.standalone_sequence_migrated {
        let last_val = pg_standalone_seq_last(&mut psql);
        recreate_sequence(&mut session, STANDALONE_SEQ_NAME, last_val + 5, 5).await;
        ckpt.standalone_sequence_migrated = true;
    }
    seq_reports.push(SequenceReconciliation {
        sequence_name: STANDALONE_SEQ_NAME.to_string(),
        table: None,
        column: None,
        expected_next: STANDALONE_SEQ_EXPECTED_NEXT,
        increment_by: 5,
        target_max_value: None,
        migrated: true,
        collision_free: true,
    });
    atomic_write_json_fsync(&cli.checkpoint, &ckpt).expect("save post-load checkpoint");
    let _ = adapter.engine().checkpoint().await;
    let index_seq_ms = t_idx_seq.elapsed().as_millis();

    // 3. Streaming O(1)-memory multiset SHA-256 reconciliation (source PG16 vs target VartaDB).
    let t_rec = Instant::now();
    let mut table_telemetry = Vec::new();
    let mut recon_tables = Vec::new();
    let mut all_matched = true;
    for spec in TABLE_SPECS {
        let src_stats = stream_pg_table_stats(&mut psql, spec, cli.read_chunk_size);
        let tgt_stats = stream_varta_table_stats(&mut session, spec, cli.read_chunk_size).await;
        let src_sha = src_stats.digest.finalize_hex();
        let tgt_sha = tgt_stats.digest.finalize_hex();
        let matched = src_stats.rows == tgt_stats.rows
            && src_sha == tgt_sha
            && src_stats.null_text_cells == tgt_stats.null_text_cells
            && src_stats.empty_text_cells == tgt_stats.empty_text_cells;
        if !matched {
            all_matched = false;
        }
        let batches_migrated = ckpt.tables.get(spec.name).map_or(0, |p| p.batches_done);
        println!(
            "RECONCILED table={} src_rows={} tgt_rows={} src_sha256={} tgt_sha256={} \
             nulls={}/{} empties={}/{} matched={}",
            spec.name,
            src_stats.rows,
            tgt_stats.rows,
            src_sha,
            tgt_sha,
            src_stats.null_text_cells,
            tgt_stats.null_text_cells,
            src_stats.empty_text_cells,
            tgt_stats.empty_text_cells,
            matched
        );
        table_telemetry.push(TableTelemetry {
            table: spec.name.to_string(),
            source_rows: src_stats.rows,
            target_rows: tgt_stats.rows,
            batches_migrated,
            source_sha256: src_sha.clone(),
            target_sha256: tgt_sha.clone(),
            source_null_text_cells: src_stats.null_text_cells,
            target_null_text_cells: tgt_stats.null_text_cells,
            source_empty_text_cells: src_stats.empty_text_cells,
            target_empty_text_cells: tgt_stats.empty_text_cells,
            matched,
        });
        recon_tables.push(TableReconciliation {
            table: spec.name.to_string(),
            source_rows: src_stats.rows,
            target_rows: tgt_stats.rows,
            source_checksum: 0,
            target_checksum: 0,
            source_sha256: src_sha,
            target_sha256: tgt_sha,
            missing_rows: src_stats.rows.saturating_sub(tgt_stats.rows),
            extra_rows: tgt_stats.rows.saturating_sub(src_stats.rows),
            sample_missing_digests: Vec::new(),
            sample_extra_digests: Vec::new(),
            constraint_violations: Vec::new(),
            matched,
        });
    }
    let reconcile_ms = t_rec.elapsed().as_millis();
    assert!(
        all_matched,
        "streaming multiset SHA-256 reconciliation failed"
    );

    // 4. Negative constraint probes + standalone sequence nextval check.
    let t_con = Instant::now();
    run_negative_constraint_probes(&mut session).await;
    verify_standalone_sequence(&mut session).await;
    let constraints_ms = t_con.elapsed().as_millis();

    // 5. Optional cutover + rollback drill (runs on 100k / 1M final verification).
    let recon_report = ReconciliationReport {
        passed: all_matched,
        tables: recon_tables,
        sequences: seq_reports.clone(),
    };
    let t_cut = Instant::now();
    let (cutover_rollback_verified, cutover_final_state) = if cli.run_cutover_drill {
        let (ok, st) =
            run_cutover_and_rollback_drill(&cli, &mut session, &current_bounds, &recon_report)
                .await;
        (Some(ok), Some(st))
    } else {
        (None, None)
    };
    let cutover_rollback_ms = t_cut.elapsed().as_millis();

    let total_ms = t_total.elapsed().as_millis();
    let mig_rps = (rows_migrated_this_run as f64) / ((migrate_ms.max(1) as f64) / 1000.0);
    let rec_rps = ((actual_total_rows * 2) as f64) / ((reconcile_ms.max(1) as f64) / 1000.0);
    let peak_rss_kib = read_proc_status_kib("VmHWM:");
    let final_rss_kib = read_proc_status_kib("VmRSS:");
    let target_disk_bytes = dir_bytes(&cli.target_dir);

    let report = ScaleTelemetryReport {
        schema_suite: "synthetic_pi3_and_beebly",
        requested_rows: cli.rows,
        actual_total_rows,
        batch_size: cli.batch_size,
        read_chunk_size: cli.read_chunk_size,
        resumed_from_checkpoint,
        resumed_from_table,
        resumed_from_last_id,
        snapshot_isolation_level: iso,
        pg_snapshot_id: snap_id,
        schema_fingerprint_sha256: fp,
        migrate_ms,
        index_seq_ms,
        reconcile_ms,
        constraints_ms,
        cutover_rollback_ms,
        total_ms,
        migrate_rows_per_sec: mig_rps,
        reconcile_rows_per_sec: rec_rps,
        peak_rss_kib,
        final_rss_kib,
        target_disk_bytes,
        constraints_negative_checks_passed: true,
        sequences_verified: seq_reports,
        cutover_rollback_verified,
        cutover_final_state,
        tables: table_telemetry,
        passed: all_matched,
    };
    let report_path = cli.output_dir.join("scale_report.json");
    atomic_write_json_fsync(&report_path, &report).expect("write scale_report.json");
    println!(
        "VARTAMIGRATE_SCALE_PASS {}",
        serde_json::to_string(&report).expect("serialize scale report")
    );

    let _ = session.logout();
    adapter.engine().shutdown_and_wait().await;
    drop(psql);
    if !cli.keep_target {
        let _ = std::fs::remove_dir_all(&cli.target_dir);
    }
}

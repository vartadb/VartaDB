//! Wave 67 Track E + ADDENDUM-001: Large-scale live PostgreSQL 16 -> VartaDB migration
//! qualification harness with fail-closed hardening controls.
//!
//! Exercises strictly synthetic `PI3` (digital signage / room booking) and `beeb.ly` (slug /
//! analytics) datasets at configurable scale (`--rows 100000` / `--rows 1000000`) under the
//! default `16 MiB` (`16_777_216`) `DiskConfig::max_frame_bytes` limit via chunked live
//! checkpoints (`--max-frame-bytes` optional override available strictly for comparison
//! diagnostics), bounded `O(1)` streaming memory for cryptographic multiset parity checks,
//! repeatable-read PG16 snapshots with strict `pg_current_snapshot()` + bounds + source digest
//! parity across resume (`--strict-snapshot-check`), fault-injected checkpoint resume,
//! existing-row mutation and equal-row-count non-PK mutation drills, corrupted-target negative
//! probe (`--verify-corrupted-target-probe`), constraint/FK/sequence validation, and verified
//! cutover/rollback drills with live post-rollback checksum reconciliation.
//!
//! Batch write note: each `--batch-size` batch runs inside a single durable `session.begin(None)`
//! -> parameterized `INSERT ... ON CONFLICT (_id) DO NOTHING` -> `session.commit().await`
//! transaction (1,000 WAL `fsync` commits for 1M rows at `--batch-size 1000`). Multi-row
//! `INSERT` is not used inside `session.begin` because `varta-sql` lowers multi-row `INSERT` to
//! `IrStatement::TransactionBlock`, which `varta-core` disallows inside an active managed
//! session transaction, and autocommit 50-row chunks (default `VqlLimits::max_tokens=4096`)
//! would multiply WAL `fsync`s 20x.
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
    restore_pitr_to_commit_seq, AdapterBudgets, AdapterQueryResult, AdapterSession, Credentials,
    DiskConfig, DurabilityMode, EncryptionKey, EngineConfig, ErrorCode, ExperimentalEngineAdapter,
    Params, SecretString, Value,
};
use varta_migrate::{
    atomic_write_json_fsync, canonical_row_encoding, execute_cutover, execute_rollback,
    execute_rollback_with_pitr, prepare_cutover, prepare_cutover_with_vdbk_backup, quote_pg_ident,
    quote_pg_literal, AppProfile, CellValue, CutoverManifest, CutoverState, LogicalRow,
    MigrateError, PitrCutoverConfig, PitrRestoreSource, PitrRollbackConfig,
    PostCutoverTxnDisposition, ReconciliationReport, SequenceReconciliation, TableReconciliation,
    PRODUCTION_MIGRATION_STATUS, SESSIONS_MANAGEMENT_STATUS,
};
use varta_security::sha256_hex;
use varta_types::Timestamp;

const EOB_SENTINEL: &str = "__VARTA_SCALE_EOB_7F3A9C__";
const STANDALONE_SEQ_NAME: &str = "beebly_audit_seq";
const STANDALONE_SEQ_EXPECTED_NEXT: i64 = 5010;
/// Default `DiskConfig::max_frame_bytes` (`16 MiB`, matching `varta_storage::DiskConfig::default()`).
const DEFAULT_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const EXIT_SOURCE_MUTATION: i32 = 3;
const EXIT_RECONCILE_MISMATCH: i32 = 4;
const EXIT_SIMULATED_FAULT: i32 = 10;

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

const SYN_SITES_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "site_code",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "site_name",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "timezone",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "parent_id",
        kind: ColKind::BigInt,
        nullable: true,
    },
    ColSpec {
        name: "is_active",
        kind: ColKind::Bool,
        nullable: false,
    },
    ColSpec {
        name: "created_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const SYN_DISPLAYS_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "site_id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "display_code",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "resolution",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "is_online",
        kind: ColKind::Bool,
        nullable: false,
    },
    ColSpec {
        name: "last_heartbeat_label",
        kind: ColKind::Text,
        nullable: true,
    },
    ColSpec {
        name: "last_seen_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const SYN_SCHEDULES_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "site_id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "display_id",
        kind: ColKind::BigInt,
        nullable: true,
    },
    ColSpec {
        name: "slot_code",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "playlist_name",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "duration_secs",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "starts_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const SYN_WORKSPACES_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "workspace_id",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "region",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "display_name",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "plan_tier",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "is_active",
        kind: ColKind::Bool,
        nullable: false,
    },
    ColSpec {
        name: "created_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const SYN_MEMBERSHIPS_COLS: &[ColSpec] = &[
    ColSpec {
        name: "id",
        kind: ColKind::BigInt,
        nullable: false,
    },
    ColSpec {
        name: "workspace_id",
        kind: ColKind::Text,
        nullable: true,
    },
    ColSpec {
        name: "region",
        kind: ColKind::Text,
        nullable: true,
    },
    ColSpec {
        name: "member_email",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "role_name",
        kind: ColKind::Text,
        nullable: false,
    },
    ColSpec {
        name: "joined_at",
        kind: ColKind::Timestamp,
        nullable: false,
    },
];

const SYN_SITES_SPEC: TableSpec = TableSpec {
    name: "syn_sites",
    columns: SYN_SITES_COLS,
    create_table_sql: "CREATE TABLE syn_sites (\
        _id TEXT PRIMARY KEY, \
        id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
        site_code TEXT NOT NULL, \
        site_name TEXT NOT NULL, \
        timezone TEXT NOT NULL, \
        parent_id BIGINT, \
        is_active BOOLEAN NOT NULL, \
        created_at TIMESTAMP NOT NULL, \
        UNIQUE (id), \
        UNIQUE (site_code), \
        FOREIGN KEY (parent_id) REFERENCES syn_sites (id), \
        CHECK (parent_id <> id));",
    id_index_sql: "CREATE UNIQUE INDEX idx_syn_sites_id ON syn_sites (id);",
};

const SYN_DISPLAYS_SPEC: TableSpec = TableSpec {
    name: "syn_displays",
    columns: SYN_DISPLAYS_COLS,
    create_table_sql: "CREATE TABLE syn_displays (\
        _id TEXT PRIMARY KEY, \
        id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
        site_id BIGINT NOT NULL, \
        display_code TEXT NOT NULL, \
        resolution TEXT NOT NULL, \
        is_online BOOLEAN NOT NULL, \
        last_heartbeat_label TEXT, \
        last_seen_at TIMESTAMP NOT NULL, \
        UNIQUE (id), \
        UNIQUE (display_code), \
        FOREIGN KEY (site_id) REFERENCES syn_sites (id));",
    id_index_sql: "CREATE UNIQUE INDEX idx_syn_displays_id ON syn_displays (id);",
};

const SYN_SCHEDULES_SPEC: TableSpec = TableSpec {
    name: "syn_schedules",
    columns: SYN_SCHEDULES_COLS,
    create_table_sql: "CREATE TABLE syn_schedules (\
        _id TEXT PRIMARY KEY, \
        id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
        site_id BIGINT NOT NULL, \
        display_id BIGINT, \
        slot_code TEXT NOT NULL, \
        playlist_name TEXT NOT NULL, \
        duration_secs BIGINT NOT NULL, \
        starts_at TIMESTAMP NOT NULL, \
        UNIQUE (id), \
        UNIQUE (site_id, slot_code), \
        FOREIGN KEY (site_id) REFERENCES syn_sites (id), \
        FOREIGN KEY (display_id) REFERENCES syn_displays (id), \
        CHECK (duration_secs > 0));",
    id_index_sql: "CREATE UNIQUE INDEX idx_syn_schedules_id ON syn_schedules (id);",
};

const PI3_ROOMS_SPEC: TableSpec = TableSpec {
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
};

const PI3_BOOKINGS_SPEC: TableSpec = TableSpec {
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
};

const SYN_WORKSPACES_SPEC: TableSpec = TableSpec {
    name: "syn_workspaces",
    columns: SYN_WORKSPACES_COLS,
    create_table_sql: "CREATE TABLE syn_workspaces (\
        _id TEXT PRIMARY KEY, \
        id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
        workspace_id TEXT NOT NULL, \
        region TEXT NOT NULL, \
        display_name TEXT NOT NULL, \
        plan_tier TEXT NOT NULL, \
        is_active BOOLEAN NOT NULL, \
        created_at TIMESTAMP NOT NULL, \
        UNIQUE (id), \
        UNIQUE (workspace_id, region));",
    id_index_sql: "CREATE UNIQUE INDEX idx_syn_workspaces_id ON syn_workspaces (id);",
};

const SYN_MEMBERSHIPS_SPEC: TableSpec = TableSpec {
    name: "syn_memberships",
    columns: SYN_MEMBERSHIPS_COLS,
    create_table_sql: "CREATE TABLE syn_memberships (\
        _id TEXT PRIMARY KEY, \
        id BIGINT GENERATED BY DEFAULT AS IDENTITY NOT NULL, \
        workspace_id TEXT, \
        region TEXT, \
        member_email TEXT NOT NULL, \
        role_name TEXT NOT NULL, \
        joined_at TIMESTAMP NOT NULL, \
        UNIQUE (id), \
        UNIQUE (workspace_id, member_email), \
        FOREIGN KEY (workspace_id, region) REFERENCES syn_workspaces (workspace_id, region));",
    id_index_sql: "CREATE UNIQUE INDEX idx_syn_memberships_id ON syn_memberships (id);",
};

const BEEBLY_LINKS_SPEC: TableSpec = TableSpec {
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
};

const BEEBLY_CLICKS_SPEC: TableSpec = TableSpec {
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
};

const PI3_FULL_SPECS: &[TableSpec] = &[
    SYN_SITES_SPEC,
    SYN_DISPLAYS_SPEC,
    SYN_SCHEDULES_SPEC,
    PI3_ROOMS_SPEC,
    PI3_BOOKINGS_SPEC,
];

const BEEBLY_FULL_SPECS: &[TableSpec] = &[
    SYN_WORKSPACES_SPEC,
    SYN_MEMBERSHIPS_SPEC,
    BEEBLY_LINKS_SPEC,
    BEEBLY_CLICKS_SPEC,
];

const COMBINED_FULL_SPECS: &[TableSpec] = &[
    SYN_SITES_SPEC,
    SYN_DISPLAYS_SPEC,
    SYN_SCHEDULES_SPEC,
    PI3_ROOMS_SPEC,
    PI3_BOOKINGS_SPEC,
    SYN_WORKSPACES_SPEC,
    SYN_MEMBERSHIPS_SPEC,
    BEEBLY_LINKS_SPEC,
    BEEBLY_CLICKS_SPEC,
];

fn active_table_specs(profile: AppProfile) -> &'static [TableSpec] {
    match profile {
        AppProfile::Pi3 => PI3_FULL_SPECS,
        AppProfile::Beebly => BEEBLY_FULL_SPECS,
        AppProfile::Combined => COMBINED_FULL_SPECS,
    }
}

fn has_standalone_seq(profile: AppProfile) -> bool {
    matches!(profile, AppProfile::Beebly | AppProfile::Combined)
}

fn has_pi3(profile: AppProfile) -> bool {
    matches!(profile, AppProfile::Pi3 | AppProfile::Combined)
}

fn has_beebly(profile: AppProfile) -> bool {
    matches!(profile, AppProfile::Beebly | AppProfile::Combined)
}

fn drill_columns(table: &str) -> (&'static str, &'static str) {
    match table {
        "pi3_bookings" => ("screen_label", "attendees"),
        "pi3_rooms" => ("notes", "capacity"),
        "beebly_clicks" => ("referrer", "latency_ms"),
        "beebly_links" => ("campaign_tag", "click_limit"),
        other => panic!("unsupported --drill-table '{other}'; expected one of: pi3_bookings, pi3_rooms, beebly_clicks, beebly_links"),
    }
}

#[derive(Debug)]
struct CliArgs {
    mode: RunMode,
    profile: AppProfile,
    drill_table: String,
    rows: usize,
    output_dir: PathBuf,
    checkpoint: PathBuf,
    target_dir: PathBuf,
    batch_size: usize,
    read_chunk_size: usize,
    max_frame_bytes: usize,
    fail_on_batch: Option<(String, usize)>,
    strict_snapshot_check: bool,
    verify_corrupted_target_probe: bool,
    run_cutover_drill: bool,
    run_pitr_cutover_drill: bool,
    keep_target: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunMode {
    Seed,
    Migrate,
    VerifyMutationDetection,
    VerifyExistingRowMutation,
    VerifyEqualRowcountMutation,
    VerifySnapshotSemantics,
    VerifySqlSemantics,
}

fn print_usage() {
    println!(
        "Usage: migrate_pg_scale [OPTIONS]\n\
         Modes:\n\
           --seed-only                       Seed synthetic PI3/beeb.ly dataset in PG16\n\
           --verify-mutation-detection       Prove snapshot isolation + row-insert drift detection\n\
           --verify-existing-row-mutation    Interrupt -> mutate id<=last_id -> assert resume exits 3\n\
           --verify-equal-rowcount-mutation  Mutate 1 non-PK cell (same count/bounds) -> assert digest fails closed\n\
           --verify-snapshot-semantics       Prove equal-snapshot digest-only catch + unrelated XID activity fail-closed\n\
           --verify-sql-semantics            Compare PG16 vs VartaDB on composite UNIQUE NULL, composite/self FKs, same-txn parent+child\n\
         Options:\n\
           --profile <pi3|beebly|combined>   Synthetic app profile (default: combined)\n\
           --drill-table <NAME>              Target table for mutation/resume drills (default per profile)\n\
           --rows <N|100k|1m>                Total synthetic rows (default: 100000, min: 100)\n\
           --output-dir <PATH>               Report/log output directory\n\
           --checkpoint <PATH>               Checkpoint JSON path\n\
           --target-dir <PATH>               Encrypted VartaDB target directory\n\
           --batch-size <N>                  Migration write batch size (default: 1000)\n\
           --read-chunk-size <N>             Streaming read chunk size (1..=100000, default: 10000)\n\
           --max-frame-bytes <BYTES>         DiskConfig::max_frame_bytes (default: {DEFAULT_MAX_FRAME_BYTES}; override for diagnostics only)\n\
           --fail-on-batch <table:index>     Inject SimulatedFault (exit {EXIT_SIMULATED_FAULT})\n\
           --strict-snapshot-check           Enforce pg_current_snapshot(), bounds, and per-table source SHA-256 across resume\n\
           --verify-corrupted-target-probe   Mutate 1 target cell, assert matched=false & fail closed, then restore\n\
           --run-cutover-drill               Run cutover, negative rollback, cleanup, and post-rollback reconciliation\n\
           --run-pitr-cutover-drill          Run encrypted VDBK v2 backup + restore_pitr_to_commit_seq rollback + negative controls\n\
           --keep-target                     Keep target directory after run\n\
           -h, --help                        Print this help text"
    );
}

fn next_arg(args: &[String], i: &mut usize, flag: &str) -> String {
    *i += 1;
    args.get(*i)
        .cloned()
        .unwrap_or_else(|| panic!("missing value for {flag}"))
}

fn parse_args() -> CliArgs {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = RunMode::Migrate;
    let mut profile = AppProfile::Combined;
    let mut drill_table: Option<String> = None;
    let mut rows = 100_000usize;
    let mut output_dir = std::env::temp_dir().join("varta-migrate-scale-out");
    let mut checkpoint: Option<PathBuf> = None;
    let mut target_dir: Option<PathBuf> = None;
    let mut batch_size = 1_000usize;
    let mut read_chunk_size = 10_000usize;
    let mut max_frame_bytes = DEFAULT_MAX_FRAME_BYTES;
    let mut fail_on_batch: Option<(String, usize)> = None;
    let mut strict_snapshot_check = false;
    let mut verify_corrupted_target_probe = false;
    let mut run_cutover_drill = false;
    let mut run_pitr_cutover_drill = false;
    let mut keep_target = false;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "--seed-only" => mode = RunMode::Seed,
            "--verify-mutation-detection" => mode = RunMode::VerifyMutationDetection,
            "--verify-existing-row-mutation" => mode = RunMode::VerifyExistingRowMutation,
            "--verify-equal-rowcount-mutation" => mode = RunMode::VerifyEqualRowcountMutation,
            "--verify-snapshot-semantics" => mode = RunMode::VerifySnapshotSemantics,
            "--verify-sql-semantics" => mode = RunMode::VerifySqlSemantics,
            "--profile" => {
                let raw = next_arg(&args, &mut i, "--profile");
                profile = AppProfile::parse(&raw).expect("valid --profile (pi3|beebly|combined)");
            }
            "--drill-table" => {
                drill_table = Some(next_arg(&args, &mut i, "--drill-table"));
            }
            "--rows" => {
                rows = parse_row_count(&next_arg(&args, &mut i, "--rows"));
            }
            "--output-dir" => {
                output_dir = PathBuf::from(next_arg(&args, &mut i, "--output-dir"));
            }
            "--checkpoint" => {
                checkpoint = Some(PathBuf::from(next_arg(&args, &mut i, "--checkpoint")));
            }
            "--target-dir" => {
                target_dir = Some(PathBuf::from(next_arg(&args, &mut i, "--target-dir")));
            }
            "--batch-size" => {
                batch_size = next_arg(&args, &mut i, "--batch-size")
                    .parse()
                    .expect("valid --batch-size");
                assert!(batch_size > 0, "--batch-size must be > 0");
            }
            "--read-chunk-size" => {
                read_chunk_size = next_arg(&args, &mut i, "--read-chunk-size")
                    .parse()
                    .expect("valid --read-chunk-size");
                assert!(
                    (1..=100_000).contains(&read_chunk_size),
                    "--read-chunk-size must be in 1..=100000"
                );
            }
            "--max-frame-bytes" => {
                max_frame_bytes = next_arg(&args, &mut i, "--max-frame-bytes")
                    .parse()
                    .expect("valid --max-frame-bytes");
                assert!(
                    max_frame_bytes >= 1024,
                    "--max-frame-bytes must be >= 1024 bytes"
                );
            }
            "--fail-on-batch" => {
                let raw = next_arg(&args, &mut i, "--fail-on-batch");
                let (tbl, idx) = raw
                    .split_once(':')
                    .expect("--fail-on-batch expects table:index");
                fail_on_batch = Some((tbl.to_string(), idx.parse().expect("valid batch index")));
            }
            "--strict-snapshot-check" => strict_snapshot_check = true,
            "--verify-corrupted-target-probe" => verify_corrupted_target_probe = true,
            "--run-cutover-drill" => run_cutover_drill = true,
            "--run-pitr-cutover-drill" => run_pitr_cutover_drill = true,
            "--keep-target" => keep_target = true,
            other => panic!("unknown argument: {other}"),
        }
        i += 1;
    }

    assert!(rows >= 100, "--rows must be >= 100");
    let drill_table =
        drill_table.unwrap_or_else(|| profile.default_equal_rowcount_target().0.to_string());
    let _ = drill_columns(&drill_table);
    assert!(
        active_table_specs(profile)
            .iter()
            .any(|s| s.name == drill_table),
        "--drill-table '{drill_table}' is not part of profile '{}'",
        profile.as_str()
    );
    let checkpoint = checkpoint.unwrap_or_else(|| output_dir.join("scale_checkpoint.json"));
    let target_dir = target_dir.unwrap_or_else(|| output_dir.join("varta_target"));
    CliArgs {
        mode,
        profile,
        drill_table,
        rows,
        output_dir,
        checkpoint,
        target_dir,
        batch_size,
        read_chunk_size,
        max_frame_bytes,
        fail_on_batch,
        strict_snapshot_check,
        verify_corrupted_target_probe,
        run_cutover_drill,
        run_pitr_cutover_drill,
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
    sites: usize,
    displays: usize,
    schedules: usize,
    rooms: usize,
    bookings: usize,
    workspaces: usize,
    memberships: usize,
    links: usize,
    clicks: usize,
}

impl RowSplit {
    fn count_for_table(self, table: &str) -> usize {
        match table {
            "syn_sites" => self.sites,
            "syn_displays" => self.displays,
            "syn_schedules" => self.schedules,
            "pi3_rooms" => self.rooms,
            "pi3_bookings" => self.bookings,
            "syn_workspaces" => self.workspaces,
            "syn_memberships" => self.memberships,
            "beebly_links" => self.links,
            "beebly_clicks" => self.clicks,
            other => panic!("unknown table in RowSplit: {other}"),
        }
    }
}

fn compute_row_split(profile: AppProfile, total: usize) -> RowSplit {
    let pi3_part = match profile {
        AppProfile::Pi3 => total,
        AppProfile::Beebly => 0,
        AppProfile::Combined => total / 2,
    };
    let beebly_part = total - pi3_part;

    let (sites, displays, schedules, rooms, bookings) = if pi3_part > 0 {
        let sites = (pi3_part / 20).clamp(2, 50);
        let displays = (pi3_part / 10).clamp(2, 200);
        let schedules = (pi3_part / 10).clamp(2, 500);
        let rooms = (pi3_part / 50).clamp(2, 1_000);
        let bookings = pi3_part - sites - displays - schedules - rooms;
        debug_assert_eq!(sites + displays + schedules + rooms + bookings, pi3_part);
        (sites, displays, schedules, rooms, bookings)
    } else {
        (0, 0, 0, 0, 0)
    };

    let (workspaces, memberships, links, clicks) = if beebly_part > 0 {
        let workspaces = (beebly_part / 20).clamp(2, 50);
        let memberships = (beebly_part / 10).clamp(2, 200);
        let rem = beebly_part - workspaces - memberships;
        let links = (rem / 3).max(2);
        let clicks = rem - links;
        debug_assert_eq!(workspaces + memberships + links + clicks, beebly_part);
        (workspaces, memberships, links, clicks)
    } else {
        (0, 0, 0, 0)
    };

    RowSplit {
        sites,
        displays,
        schedules,
        rooms,
        bookings,
        workspaces,
        memberships,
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

fn run_psql_with_status(conninfo: &str, sql: &str) -> (bool, String, String) {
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
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn psql");
    {
        let mut stdin = child.stdin.take().expect("psql stdin");
        writeln!(stdin, "\\set VERBOSITY verbose").expect("write verbosity");
        writeln!(stdin, "{sql}").expect("write sql");
        stdin.flush().expect("flush psql stdin");
    }
    let out = child.wait_with_output().expect("wait psql output");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Constant-memory (`O(1)`, 104 bytes) order-independent, duplicate-sensitive multiset digest.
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

    // Equal-row-count single non-PK cell change check
    let mut r_cell_a = LogicalRow::new();
    r_cell_a.insert("id".to_string(), CellValue::Int(7));
    r_cell_a.insert("latency_ms".to_string(), CellValue::Int(42));
    let mut r_cell_b = LogicalRow::new();
    r_cell_b.insert("id".to_string(), CellValue::Int(7));
    r_cell_b.insert("latency_ms".to_string(), CellValue::Int(43));
    let mut d_cell_a = MultisetDigest::new();
    d_cell_a.add_row(&r_cell_a);
    let mut d_cell_b = MultisetDigest::new();
    d_cell_b.add_row(&r_cell_b);
    assert_ne!(
        d_cell_a.finalize_hex(),
        d_cell_b.finalize_hex(),
        "single non-PK cell mutation must change multiset digest"
    );
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TableSnapshotBounds {
    row_count: usize,
    min_id: Option<i64>,
    max_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TableSourceDigest {
    row_count: usize,
    sha256: String,
    null_text_cells: u64,
    empty_text_cells: u64,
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
    #[serde(default)]
    pg_snapshot_id: Option<String>,
    source_bounds: BTreeMap<String, TableSnapshotBounds>,
    #[serde(default)]
    source_digests: BTreeMap<String, TableSourceDigest>,
    tables: BTreeMap<String, ScaleTableProgress>,
    standalone_sequence_migrated: bool,
    #[serde(default)]
    prior_load_elapsed_ms: u128,
    #[serde(default)]
    prior_rows_migrated: usize,
}

#[derive(Debug, Clone, Serialize)]
struct PostRollbackSequenceCheck {
    sequence_name: String,
    expected_next: i64,
    first_nextval: i64,
    second_nextval: i64,
    increment_by: i64,
    pg_source_last_value: Option<i64>,
    matched: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ChunkedCheckpointStats {
    chunk_files: usize,
    index_files: usize,
    max_file_bytes: u64,
    total_bytes: u64,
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
    app_profile: &'static str,
    pi3_schema_fingerprint_sha256: String,
    beebly_schema_fingerprint_sha256: String,
    production_migration_authorization: &'static str,
    sessions_management_status: &'static str,
    requested_rows: usize,
    actual_total_rows: usize,
    batch_size: usize,
    read_chunk_size: usize,
    max_frame_bytes: usize,
    max_frame_bytes_is_default: bool,
    chunked_live_checkpoint_verified: bool,
    checkpoint_chunk_files: usize,
    checkpoint_index_files: usize,
    max_checkpoint_file_bytes: u64,
    resumed_from_checkpoint: bool,
    resumed_from_table: Option<String>,
    resumed_from_last_id: Option<i64>,
    strict_snapshot_check: bool,
    snapshot_id_matched_on_resume: Option<bool>,
    source_digests_matched_on_resume: Option<bool>,
    snapshot_isolation_level: String,
    pg_snapshot_id: String,
    schema_fingerprint_sha256: String,
    migrate_ms: u128,
    prior_load_elapsed_ms: u128,
    prior_rows_migrated: usize,
    full_dataset_end_to_end_load_ms: u128,
    full_dataset_end_to_end_load_rows: usize,
    full_dataset_end_to_end_load_rows_per_sec: f64,
    resumed_migration_ms: u128,
    resumed_migration_rows: usize,
    resumed_migration_rows_per_sec: f64,
    index_seq_ms: u128,
    reconcile_ms: u128,
    reconciliation_ms: u128,
    constraints_ms: u128,
    cutover_rollback_ms: u128,
    total_ms: u128,
    reconciliation_rows_per_sec: f64,
    peak_rss_kib: Option<u64>,
    final_rss_kib: Option<u64>,
    target_disk_bytes: u64,
    constraints_negative_checks_passed: bool,
    corrupted_target_probe_verified: Option<bool>,
    sequences_verified: Vec<SequenceReconciliation>,
    cutover_rollback_verified: Option<bool>,
    pre_cutover_backup_verified: Option<bool>,
    post_rollback_reconciliation_passed: Option<bool>,
    post_rollback_sequences_verified: Option<bool>,
    post_rollback_sequence_checks: Vec<PostRollbackSequenceCheck>,
    cutover_final_state: Option<String>,
    vdbk_v2_backup_verified: Option<bool>,
    pitr_restore_verified: Option<bool>,
    pitr_cutover_verified: Option<bool>,
    pitr_pre_cutover_seq: Option<u64>,
    pitr_restored_commit_seq: Option<u64>,
    tables: Vec<TableTelemetry>,
    passed: bool,
}

const PITR_CAPABILITY_BOUNDARY: &str = "ADR-0040 / W73-PITR-POST-CKPT-01 (RC11): post-checkpoint targeted PITR succeeds within [checkpoint_commit_seq, backup_commit_seq] using AEAD-authenticated WAL floor metadata; reclaimed pre-checkpoint targets and target_commit_seq==0 fail closed.";
const UNCKPT_SIBLING_ROWS_PER_TABLE: usize = 25;

#[derive(Debug, Clone, Serialize)]
struct PitrCutoverDrillReport {
    app_profile: &'static str,
    cutover_id: String,
    vdbk_v2_backup_verified: bool,
    vdbk_v2_manifest_sha256: Option<String>,
    pitr_restore_verified: bool,
    pitr_cutover_verified: bool,
    pre_cutover_seq: u64,
    pre_cutover_wal_seq: Option<u64>,
    pre_cutover_commit_seq_verified: Option<bool>,
    pre_cutover_frames_copied: Option<u64>,
    forensic_wal_seq: Option<u64>,
    forensic_commit_seq_verified: Option<bool>,
    forensic_frames_copied: Option<u64>,
    rollback_active_write_endpoint_matches_source: bool,
    post_cutover_commit_seq: Option<u64>,
    rollback_target_commit_seq: Option<u64>,
    pitr_restored_commit_seq: u64,
    pitr_restore_source: &'static str,
    post_cutover_txn_disposition: Option<PostCutoverTxnDisposition>,
    post_ckpt_pitr_restore_verified: bool,
    post_ckpt_pre_cutover_seq: u64,
    post_ckpt_checkpoint_commit_seq: Option<u64>,
    post_ckpt_pre_cutover_wal_seq: Option<u64>,
    post_ckpt_pre_cutover_commit_seq_verified: Option<bool>,
    post_ckpt_pre_cutover_frames_copied: Option<u64>,
    post_ckpt_forensic_wal_seq: Option<u64>,
    post_ckpt_forensic_commit_seq_verified: Option<bool>,
    post_ckpt_forensic_frames_copied: Option<u64>,
    post_ckpt_rollback_endpoint_matches_source: bool,
    post_ckpt_restored_commit_seq: u64,
    post_ckpt_restored_latest_commit_seq: u64,
    post_ckpt_vdbk_v2_manifest_sha256: Option<String>,
    post_ckpt_zero_seq_rejected: bool,
    post_ckpt_pre_ckpt_boundary_rejected: Option<bool>,
    post_ckpt_future_seq_rejected: bool,
    post_ckpt_manifest_vdb_tamper_rejected: bool,
    post_ckpt_security_catalog_wrong_pw_rejected: bool,
    post_ckpt_sequences_verified: bool,
    post_ckpt_negative_constraints_passed: bool,
    post_ckpt_duplicate_pk_idempotent_passed: bool,
    post_ckpt_restored_reconciliation_passed: bool,
    post_ckpt_row_absent: bool,
    uncheckpointed_pitr_drill_verified: bool,
    uncheckpointed_sibling_rows_seeded: usize,
    pitr_capability_boundary: &'static str,
    wrong_key_rejected: bool,
    future_seq_rejected: bool,
    corrupt_manifest_rejected: bool,
    manifest_vdb_tamper_rejected: bool,
    source_drift_rejected: bool,
    restored_reconciliation_passed: bool,
    post_cutover_row_absent: bool,
    tables_verified: usize,
    production_migration_authorization: &'static str,
    sessions_management_status: &'static str,
    elapsed_ms: u128,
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

fn schema_fingerprint_for_specs(specs: &[TableSpec], include_standalone_seq: bool) -> String {
    let mut buf = String::new();
    for spec in specs {
        buf.push_str(spec.name);
        buf.push(':');
        buf.push_str(spec.create_table_sql);
        buf.push('\n');
    }
    if include_standalone_seq {
        buf.push_str(STANDALONE_SEQ_NAME);
    }
    sha256_hex(buf.as_bytes())
}

fn schema_fingerprint(profile: AppProfile) -> String {
    schema_fingerprint_for_specs(active_table_specs(profile), has_standalone_seq(profile))
}

fn seed_synthetic_pg16(conninfo: &str, profile: AppProfile, total_rows: usize) {
    let split = compute_row_split(profile, total_rows);
    let t0 = Instant::now();
    let mut sql = String::from(
        "DROP TABLE IF EXISTS public.beebly_clicks, public.beebly_links, \
         public.syn_memberships, public.syn_workspaces, \
         public.pi3_bookings, public.pi3_rooms, \
         public.syn_schedules, public.syn_displays, public.syn_sites CASCADE;\n",
    );
    sql.push_str(&format!(
        "DROP SEQUENCE IF EXISTS public.{STANDALONE_SEQ_NAME};\n"
    ));

    if has_pi3(profile) {
        sql.push_str(&format!(
            "CREATE TABLE public.syn_sites (\n\
               id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
               site_code TEXT NOT NULL UNIQUE,\n\
               site_name TEXT NOT NULL,\n\
               timezone TEXT NOT NULL,\n\
               parent_id BIGINT REFERENCES public.syn_sites (id),\n\
               is_active BOOLEAN NOT NULL,\n\
               created_at TIMESTAMPTZ NOT NULL,\n\
               CHECK (parent_id <> id)\n\
             );\n\
             CREATE TABLE public.syn_displays (\n\
               id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
               site_id BIGINT NOT NULL REFERENCES public.syn_sites (id),\n\
               display_code TEXT NOT NULL UNIQUE,\n\
               resolution TEXT NOT NULL,\n\
               is_online BOOLEAN NOT NULL,\n\
               last_heartbeat_label TEXT,\n\
               last_seen_at TIMESTAMPTZ NOT NULL\n\
             );\n\
             CREATE TABLE public.syn_schedules (\n\
               id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
               site_id BIGINT NOT NULL REFERENCES public.syn_sites (id),\n\
               display_id BIGINT REFERENCES public.syn_displays (id),\n\
               slot_code TEXT NOT NULL,\n\
               playlist_name TEXT NOT NULL,\n\
               duration_secs BIGINT NOT NULL CHECK (duration_secs > 0),\n\
               starts_at TIMESTAMPTZ NOT NULL,\n\
               UNIQUE (site_id, slot_code)\n\
             );\n\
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
             INSERT INTO public.syn_sites \
               (id, site_code, site_name, timezone, parent_id, is_active, created_at)\n\
             SELECT g, 'SITE-' || lpad(g::text, 4, '0'), 'Synthetic Site ' || g::text, 'UTC',\n\
                    CASE WHEN g = 1 THEN NULL ELSE 1 END, TRUE,\n\
                    '2026-01-01T00:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
             FROM generate_series(1, {sites}) AS g;\n\
             INSERT INTO public.syn_displays \
               (id, site_id, display_code, resolution, is_online, last_heartbeat_label, last_seen_at)\n\
             SELECT g, ((g - 1) % {sites}) + 1, 'DISP-' || lpad(g::text, 5, '0'),\n\
                    CASE WHEN g % 2 = 0 THEN '3840x2160' ELSE '1920x1080' END, (g % 4 <> 0),\n\
                    CASE WHEN g % 3 = 0 THEN NULL WHEN g % 3 = 1 THEN '' ELSE 'hb-' || g::text END,\n\
                    '2026-01-10T00:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
             FROM generate_series(1, {displays}) AS g;\n\
             INSERT INTO public.syn_schedules \
               (id, site_id, display_id, slot_code, playlist_name, duration_secs, starts_at)\n\
             SELECT g, ((g - 1) % {sites}) + 1,\n\
                    CASE WHEN g % 4 = 0 THEN NULL ELSE ((g - 1) % {displays}) + 1 END,\n\
                    'SLOT-' || lpad(g::text, 6, '0'), 'Synthetic Playlist ' || ((g % 7) + 1)::text,\n\
                    ((g % 10) + 1) * 60,\n\
                    '2026-01-11T08:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
             FROM generate_series(1, {schedules}) AS g;\n\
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
             SELECT setval(pg_get_serial_sequence('public.syn_sites', 'id'), {sites});\n\
             SELECT setval(pg_get_serial_sequence('public.syn_displays', 'id'), {displays});\n\
             SELECT setval(pg_get_serial_sequence('public.syn_schedules', 'id'), {schedules});\n\
             SELECT setval(pg_get_serial_sequence('public.pi3_rooms', 'id'), {rooms});\n\
             SELECT setval(pg_get_serial_sequence('public.pi3_bookings', 'id'), {bookings});\n",
            sites = split.sites,
            displays = split.displays,
            schedules = split.schedules,
            rooms = split.rooms,
            bookings = split.bookings,
        ));
    }

    if has_beebly(profile) {
        sql.push_str(&format!(
            "CREATE SEQUENCE public.{STANDALONE_SEQ_NAME} START WITH 5000 INCREMENT BY 5 MINVALUE 5000 NO CYCLE;\n\
             SELECT nextval('public.{STANDALONE_SEQ_NAME}');\n\
             SELECT nextval('public.{STANDALONE_SEQ_NAME}');\n\
             CREATE TABLE public.syn_workspaces (\n\
               id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
               workspace_id TEXT NOT NULL,\n\
               region TEXT NOT NULL,\n\
               display_name TEXT NOT NULL,\n\
               plan_tier TEXT NOT NULL,\n\
               is_active BOOLEAN NOT NULL,\n\
               created_at TIMESTAMPTZ NOT NULL,\n\
               UNIQUE (workspace_id, region)\n\
             );\n\
             CREATE TABLE public.syn_memberships (\n\
               id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n\
               workspace_id TEXT,\n\
               region TEXT,\n\
               member_email TEXT NOT NULL,\n\
               role_name TEXT NOT NULL,\n\
               joined_at TIMESTAMPTZ NOT NULL,\n\
               UNIQUE (workspace_id, member_email),\n\
               FOREIGN KEY (workspace_id, region) REFERENCES public.syn_workspaces (workspace_id, region)\n\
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
             INSERT INTO public.syn_workspaces \
               (id, workspace_id, region, display_name, plan_tier, is_active, created_at)\n\
             SELECT g, 'ws-' || lpad(g::text, 3, '0'),\n\
                    CASE WHEN g % 2 = 1 THEN 'ap-se' ELSE 'us-east' END,\n\
                    'Synthetic Workspace ' || g::text,\n\
                    CASE WHEN g % 2 = 0 THEN 'team' ELSE 'standard' END, TRUE,\n\
                    '2026-01-01T00:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
             FROM generate_series(1, {workspaces}) AS g;\n\
             INSERT INTO public.syn_memberships \
               (id, workspace_id, region, member_email, role_name, joined_at)\n\
             SELECT g,\n\
                    CASE WHEN g % 4 IN (1, 2) THEN 'ws-' || lpad((((g - 1) % {workspaces}) + 1)::text, 3, '0') ELSE NULL END,\n\
                    CASE WHEN g % 4 IN (1, 3) THEN CASE WHEN (((g - 1) % {workspaces}) + 1) % 2 = 1 THEN 'ap-se' ELSE 'us-east' END ELSE NULL END,\n\
                    'member-' || g::text || '@synthetic.example',\n\
                    CASE WHEN g % 3 = 0 THEN 'editor' ELSE 'viewer' END,\n\
                    '2026-01-03T00:00:00Z'::timestamptz + (g || ' seconds')::interval\n\
             FROM generate_series(1, {memberships}) AS g;\n\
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
             SELECT setval(pg_get_serial_sequence('public.syn_workspaces', 'id'), {workspaces});\n\
             SELECT setval(pg_get_serial_sequence('public.syn_memberships', 'id'), {memberships});\n\
             SELECT setval(pg_get_serial_sequence('public.beebly_links', 'id'), {links});\n\
             SELECT setval(pg_get_serial_sequence('public.beebly_clicks', 'id'), {clicks});",
            workspaces = split.workspaces,
            memberships = split.memberships,
            links = split.links,
            clicks = split.clicks,
        ));
    }
    let _ = run_psql_oneshot(conninfo, &sql);
    // Run VACUUM (FREEZE, ANALYZE) in its own autocommit statement (outside any txn block)
    // to freeze seeded tuples and catalog rows and clear n_ins_since_vacuum / n_mod_since_analyze
    // in this synthetic CI DB. Keep autovacuum=on so snapshot-drift tests remain realistic.
    let _ = run_psql_oneshot(conninfo, "VACUUM (FREEZE, ANALYZE);");
    // Wait until cluster-wide autovacuum workers finish and pg_current_snapshot() remains stable
    // for 2s (CI harness stabilization only; --strict-snapshot-check itself is unchanged).
    // Production PG16 migrations must NOT rely on VACUUM ANALYZE or snapshot equality alone —
    // use a write freeze, held pg_export_snapshot(), or logical replication slot.
    let settle_t0 = Instant::now();
    let max_settle = Duration::from_secs(60);
    let mut stable_since: Option<Instant> = None;
    let mut last_snap = String::new();
    let settled_snap = loop {
        let workers: i64 = run_psql_oneshot(
            conninfo,
            "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'autovacuum worker';",
        )
        .trim()
        .parse()
        .expect("parse autovacuum worker count");
        let cur_snap = run_psql_oneshot(conninfo, "SELECT pg_current_snapshot()::text;")
            .trim()
            .to_string();
        if workers == 0 && cur_snap == last_snap {
            let since = *stable_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_secs(2) {
                break cur_snap;
            }
        } else {
            last_snap = cur_snap;
            stable_since = None;
        }
        assert!(
            settle_t0.elapsed() < max_settle,
            "PG16 cluster failed to quiesce within {}s (autovacuum_workers={workers}, last_snap={last_snap})",
            max_settle.as_secs()
        );
        std::thread::sleep(Duration::from_millis(500));
    };
    println!(
        "SEED_QUIESCENT snapshot={settled_snap} autovacuum_workers=0 settle_ms={}",
        settle_t0.elapsed().as_millis()
    );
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

fn capture_all_bounds(
    psql: &mut PsqlSession,
    profile: AppProfile,
) -> BTreeMap<String, TableSnapshotBounds> {
    let mut map = BTreeMap::new();
    for spec in active_table_specs(profile) {
        map.insert(spec.name.to_string(), query_table_bounds(psql, spec.name));
    }
    map
}

fn verify_mutation_detection(conninfo: &str, profile: AppProfile, expected_rows: usize) {
    let mut snap = PsqlSession::open(conninfo, true);
    let iso = snap.query_raw("SHOW transaction_isolation;");
    assert_eq!(iso.trim(), "repeatable read");
    let before = capture_all_bounds(&mut snap, profile);
    let total: usize = before.values().map(|b| b.row_count).sum();
    assert_eq!(
        total, expected_rows,
        "unexpected pre-mutation row count: {total} != {expected_rows}"
    );

    let (target_tbl, insert_sql, max_orig) = if matches!(profile, AppProfile::Pi3) {
        let max_orig = before["pi3_bookings"].max_id.unwrap_or(0);
        let sentinel_id = max_orig + 900_000;
        (
            "pi3_bookings",
            format!(
                "INSERT INTO public.pi3_bookings (id, room_id, booking_ref, attendees, is_confirmed, screen_label, starts_at) \
                 VALUES ({sentinel_id}, 1, 'BKG-MUT-PROBE', 1, true, 'mutation-probe', '2026-05-01T00:00:00Z');"
            ),
            max_orig,
        )
    } else {
        let max_orig = before["beebly_clicks"].max_id.unwrap_or(0);
        let sentinel_id = max_orig + 900_000;
        (
            "beebly_clicks",
            format!(
                "INSERT INTO public.beebly_clicks (id, link_id, referrer, is_bot, latency_ms, clicked_at) \
                 VALUES ({sentinel_id}, 1, 'mutation-probe', false, 1, '2026-05-01T00:00:00Z');"
            ),
            max_orig,
        )
    };
    let sentinel_id = max_orig + 900_000;
    let pre_count = before[target_tbl].row_count;

    // Mutate source on a separate connection while repeatable-read snapshot stays open.
    run_psql_oneshot(conninfo, &insert_sql);

    // 1. Open repeatable-read snapshot MUST still see pre-mutation count (snapshot isolation!).
    let during = query_table_bounds(&mut snap, target_tbl);
    assert_eq!(
        during.row_count, pre_count,
        "repeatable-read snapshot leaked concurrent mutation!"
    );

    // 2. Fresh connection checking against saved checkpoint bounds MUST detect the mutation!
    let mut fresh = PsqlSession::open(conninfo, true);
    let after = capture_all_bounds(&mut fresh, profile);
    let drift_detected = after[target_tbl].row_count != before[target_tbl].row_count
        || after[target_tbl].max_id != before[target_tbl].max_id;
    drop(fresh);
    drop(snap);

    // Always clean up synthetic sentinel row and restore identity sequence.
    run_psql_oneshot(
        conninfo,
        &format!(
            "DELETE FROM public.{target_tbl} WHERE id = {sentinel_id};\n\
             SELECT setval(pg_get_serial_sequence('public.{target_tbl}', 'id'), {});",
            max_orig.max(1)
        ),
    );
    assert!(
        drift_detected,
        "source mutation detection failed to flag synthetic row insert on {target_tbl}"
    );
    println!(
        "MUTATION_DETECTION_PASS profile={} table={target_tbl} snapshot_isolated=true drift_detected=true sentinel_id={sentinel_id}",
        profile.as_str()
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

#[derive(Debug, Clone, Serialize)]
struct ExistingRowMutationReport {
    table: String,
    mutated_id: i64,
    last_id_at_interrupt: i64,
    fail_batch_index: usize,
    max_frame_bytes: usize,
    interrupt_exit_code: Option<i32>,
    resume_exit_code: Option<i32>,
    count_unchanged: bool,
    bounds_unchanged: bool,
    snapshot_mismatch_detected: bool,
    source_digest_mismatch_detected: bool,
    restored_digest_matched: bool,
    resume_stderr: String,
    passed: bool,
}

#[derive(Debug, Clone, Serialize)]
struct EqualRowcountMutationReport {
    table: String,
    mutated_id: i64,
    column: String,
    old_value: i64,
    new_value: i64,
    row_count: usize,
    count_unchanged: bool,
    bounds_unchanged: bool,
    null_empty_counts_unchanged: bool,
    snapshot_isolated: bool,
    source_sha256_before: String,
    source_sha256_after: String,
    reconcile_matched: bool,
    fail_closed_error: String,
    restored_digest_matched: bool,
    passed: bool,
}

fn table_spec_by_name(profile: AppProfile, name: &str) -> &'static TableSpec {
    active_table_specs(profile)
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| {
            panic!(
                "unknown table spec '{name}' for profile '{}'",
                profile.as_str()
            )
        })
}

fn verify_existing_row_mutation(cli: &CliArgs, conninfo: &str) {
    let exe = std::env::current_exe().expect("current executable path");
    let drill_dir = cli.output_dir.join("existing_row_mutation_drill");
    let _ = std::fs::remove_dir_all(&drill_dir);
    let interrupt_dir = drill_dir.join("interrupted");
    let resume_dir = drill_dir.join("resumed");
    let target_dir = drill_dir.join("target");
    let ckpt_path = drill_dir.join("ckpt.json");
    std::fs::create_dir_all(&interrupt_dir).expect("create interrupt drill dir");
    std::fs::create_dir_all(&resume_dir).expect("create resume drill dir");

    let drill_table = cli.drill_table.as_str();
    let (text_col, _) = drill_columns(drill_table);
    let split = compute_row_split(cli.profile, cli.rows);
    let drill_rows = split.count_for_table(drill_table);
    let fail_batch_index = if drill_rows / cli.batch_size >= 2 {
        2
    } else {
        1
    };
    assert!(
        drill_rows > cli.batch_size,
        "--rows {} with --batch-size {} leaves too few {drill_table} rows for interrupt drill",
        cli.rows,
        cli.batch_size
    );

    let mut cmd1 = Command::new(&exe);
    cmd1.args([
        "--profile",
        cli.profile.as_str(),
        "--drill-table",
        drill_table,
        "--rows",
        &cli.rows.to_string(),
        "--output-dir",
        interrupt_dir.to_str().expect("utf8 interrupt dir"),
        "--target-dir",
        target_dir.to_str().expect("utf8 target dir"),
        "--checkpoint",
        ckpt_path.to_str().expect("utf8 ckpt path"),
        "--batch-size",
        &cli.batch_size.to_string(),
        "--read-chunk-size",
        &cli.read_chunk_size.to_string(),
        "--max-frame-bytes",
        &cli.max_frame_bytes.to_string(),
        "--strict-snapshot-check",
        "--fail-on-batch",
        &format!("{drill_table}:{fail_batch_index}"),
    ]);
    if !conninfo.is_empty() {
        cmd1.env("PG_CONNINFO", conninfo);
    }
    let out1 = cmd1.output().expect("spawn interrupted migration child");
    let stderr1 = String::from_utf8_lossy(&out1.stderr).into_owned();
    let rc1 = out1.status.code();
    assert_eq!(
        rc1,
        Some(EXIT_SIMULATED_FAULT),
        "expected SimulatedFault exit {EXIT_SIMULATED_FAULT}, got {rc1:?}: {stderr1}"
    );
    assert!(
        stderr1.contains("SimulatedFault"),
        "expected SimulatedFault marker in stderr: {stderr1}"
    );

    let (ckpt, loaded) = load_or_new_checkpoint(&ckpt_path);
    assert!(loaded, "interrupt checkpoint missing at {ckpt_path:?}");
    let last_id = ckpt
        .tables
        .get(drill_table)
        .unwrap_or_else(|| panic!("{drill_table} checkpoint entry"))
        .last_id;
    let mutated_id = 1i64;
    assert!(
        mutated_id <= last_id,
        "mutated_id={mutated_id} must be <= last_id={last_id}"
    );
    let saved_digest = ckpt
        .source_digests
        .get(drill_table)
        .unwrap_or_else(|| panic!("saved {drill_table} source digest"))
        .clone();

    let mut read_sess = PsqlSession::open(conninfo, true);
    let orig_raw = read_sess.query_raw(&format!(
        "SELECT CASE WHEN {text_col} IS NULL THEN 'N' ELSE 'T:' || {text_col} END \
         FROM public.{drill_table} WHERE id = {mutated_id};"
    ));
    let orig_encoded = orig_raw.trim_end_matches(['\r', '\n']).to_string();
    let (restore_sql, mutated_val) = if orig_encoded == "N" {
        ("NULL".to_string(), "w67-existing-row-mutated")
    } else if let Some(orig_text) = orig_encoded.strip_prefix("T:") {
        let next = if orig_text == "w67-existing-row-mutated" {
            "w67-existing-row-mutated-alt"
        } else {
            "w67-existing-row-mutated"
        };
        (quote_pg_literal(orig_text), next)
    } else {
        panic!("unexpected encoded {text_col} for id={mutated_id}: {orig_encoded:?}");
    };
    drop(read_sess);

    // Mutate an already-migrated row (id <= last_id) while leaving COUNT(*), MIN(id), MAX(id) identical.
    run_psql_oneshot(
        conninfo,
        &format!(
            "UPDATE public.{drill_table} SET {text_col} = {} WHERE id = {mutated_id};",
            quote_pg_literal(mutated_val)
        ),
    );

    let mut cmd2 = Command::new(&exe);
    cmd2.args([
        "--profile",
        cli.profile.as_str(),
        "--drill-table",
        drill_table,
        "--rows",
        &cli.rows.to_string(),
        "--output-dir",
        resume_dir.to_str().expect("utf8 resume dir"),
        "--target-dir",
        target_dir.to_str().expect("utf8 target dir"),
        "--checkpoint",
        ckpt_path.to_str().expect("utf8 ckpt path"),
        "--batch-size",
        &cli.batch_size.to_string(),
        "--read-chunk-size",
        &cli.read_chunk_size.to_string(),
        "--max-frame-bytes",
        &cli.max_frame_bytes.to_string(),
        "--strict-snapshot-check",
    ]);
    if !conninfo.is_empty() {
        cmd2.env("PG_CONNINFO", conninfo);
    }
    let out2 = cmd2.output().expect("spawn resumed migration child");
    let stderr2 = String::from_utf8_lossy(&out2.stderr).into_owned();
    let rc2 = out2.status.code();

    // Always restore the synthetic PG16 row before checking assertions.
    run_psql_oneshot(
        conninfo,
        &format!(
            "UPDATE public.{drill_table} SET {text_col} = {restore_sql} WHERE id = {mutated_id};"
        ),
    );

    let mut verify_sess = PsqlSession::open(conninfo, true);
    let restored_stats = stream_pg_table_stats(
        &mut verify_sess,
        table_spec_by_name(cli.profile, drill_table),
        cli.read_chunk_size,
    );
    let restored_digest = stats_to_source_digest(&restored_stats);
    drop(verify_sess);
    let restored_digest_matched = restored_digest == saved_digest;

    if !cli.keep_target {
        let _ = std::fs::remove_dir_all(&target_dir);
    }

    let snapshot_mismatch_detected = stderr2.contains("snapshot_mismatch");
    let source_digest_mismatch_detected = stderr2.contains("source_digest_mismatch")
        && stderr2.contains(&format!("table={drill_table}"));
    let bounds_unchanged = !stderr2.contains("bounds_mismatch");
    let count_unchanged = restored_stats.rows == saved_digest.row_count;
    let passed = rc2 == Some(EXIT_SOURCE_MUTATION)
        && stderr2.contains("SOURCE_MUTATION_DETECTED")
        && snapshot_mismatch_detected
        && source_digest_mismatch_detected
        && bounds_unchanged
        && count_unchanged
        && restored_digest_matched;

    let report = ExistingRowMutationReport {
        table: drill_table.to_string(),
        mutated_id,
        last_id_at_interrupt: last_id,
        fail_batch_index,
        max_frame_bytes: cli.max_frame_bytes,
        interrupt_exit_code: rc1,
        resume_exit_code: rc2,
        count_unchanged,
        bounds_unchanged,
        snapshot_mismatch_detected,
        source_digest_mismatch_detected,
        restored_digest_matched,
        resume_stderr: stderr2.trim().to_string(),
        passed,
    };
    let report_path = cli.output_dir.join("existing_row_mutation_report.json");
    atomic_write_json_fsync(&report_path, &report)
        .expect("write existing_row_mutation_report.json");

    assert!(
        passed,
        "existing-row mutation drill failed: {}",
        serde_json::to_string(&report).expect("serialize failure report")
    );
    println!(
        "EXISTING_ROW_MUTATION_PASS table={drill_table} mutated_id={mutated_id} \
         last_id={last_id} max_frame_bytes={} exit_code={} count_unchanged=true \
         bounds_unchanged=true snapshot_mismatch=true source_digest_mismatch=true \
         restored_digest_matched=true",
        cli.max_frame_bytes, EXIT_SOURCE_MUTATION
    );
}

fn verify_equal_rowcount_mutation(cli: &CliArgs, conninfo: &str) {
    let drill_table = cli.drill_table.as_str();
    let (_, int_col) = drill_columns(drill_table);
    let drill_spec = table_spec_by_name(cli.profile, drill_table);
    let mut snap = PsqlSession::open(conninfo, true);
    let iso = snap.query_raw("SHOW transaction_isolation;");
    assert_eq!(iso.trim(), "repeatable read");
    let before_bounds = capture_all_bounds(&mut snap, cli.profile);
    let total: usize = before_bounds.values().map(|b| b.row_count).sum();
    assert_eq!(
        total, cli.rows,
        "unexpected pre-mutation row count: {total} != {}",
        cli.rows
    );
    let max_id = before_bounds[drill_table].max_id.unwrap_or(1);
    let target_id = (max_id / 2).max(1);
    let orig_val: i64 = snap
        .query_raw(&format!(
            "SELECT {int_col} FROM public.{drill_table} WHERE id = {target_id};"
        ))
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("parse orig {drill_table}.{int_col}"));
    let new_val = orig_val.checked_add(1).unwrap_or(0);
    assert_ne!(orig_val, new_val);
    let before_stats = stream_pg_table_stats(&mut snap, drill_spec, cli.read_chunk_size);
    let before_sha = before_stats.digest.finalize_hex();

    // Mutate a single non-PK column value on a separate connection (COUNT/MIN/MAX unchanged).
    run_psql_oneshot(
        conninfo,
        &format!("UPDATE public.{drill_table} SET {int_col} = {new_val} WHERE id = {target_id};"),
    );

    // Open repeatable-read snapshot MUST still see pre-mutation digest.
    let during_stats = stream_pg_table_stats(&mut snap, drill_spec, cli.read_chunk_size);
    let snapshot_isolated =
        during_stats.rows == before_stats.rows && during_stats.digest.finalize_hex() == before_sha;

    // Fresh connection captures mutated source state.
    let mut fresh = PsqlSession::open(conninfo, true);
    let after_bounds = capture_all_bounds(&mut fresh, cli.profile);
    let after_stats = stream_pg_table_stats(&mut fresh, drill_spec, cli.read_chunk_size);
    drop(fresh);
    drop(snap);

    // Always restore original non-PK cell value before assertions.
    run_psql_oneshot(
        conninfo,
        &format!("UPDATE public.{drill_table} SET {int_col} = {orig_val} WHERE id = {target_id};"),
    );

    let mut verify_sess = PsqlSession::open(conninfo, true);
    let restored_stats = stream_pg_table_stats(&mut verify_sess, drill_spec, cli.read_chunk_size);
    drop(verify_sess);
    let restored_digest_matched = restored_stats.rows == before_stats.rows
        && restored_stats.digest.finalize_hex() == before_sha;

    let count_unchanged = after_bounds[drill_table].row_count
        == before_bounds[drill_table].row_count
        && after_stats.rows == before_stats.rows;
    let bounds_unchanged = after_bounds == before_bounds;
    let null_empty_counts_unchanged = after_stats.null_text_cells == before_stats.null_text_cells
        && after_stats.empty_text_cells == before_stats.empty_text_cells;
    let (tel, _) = reconcile_table_parity(drill_table, &before_stats, &after_stats, 0);
    let fail_closed_err = ensure_reconciliation_passed(std::slice::from_ref(&tel)).err();
    let passed = snapshot_isolated
        && count_unchanged
        && bounds_unchanged
        && null_empty_counts_unchanged
        && tel.source_sha256 != tel.target_sha256
        && !tel.matched
        && fail_closed_err.is_some()
        && restored_digest_matched;

    let report = EqualRowcountMutationReport {
        table: drill_table.to_string(),
        mutated_id: target_id,
        column: int_col.to_string(),
        old_value: orig_val,
        new_value: new_val,
        row_count: before_stats.rows,
        count_unchanged,
        bounds_unchanged,
        null_empty_counts_unchanged,
        snapshot_isolated,
        source_sha256_before: before_sha,
        source_sha256_after: tel.target_sha256,
        reconcile_matched: tel.matched,
        fail_closed_error: fail_closed_err.unwrap_or_default(),
        restored_digest_matched,
        passed,
    };
    let report_path = cli.output_dir.join("equal_rowcount_mutation_report.json");
    atomic_write_json_fsync(&report_path, &report)
        .expect("write equal_rowcount_mutation_report.json");

    assert!(
        passed,
        "equal-row-count mutation drill failed: {}",
        serde_json::to_string(&report).expect("serialize failure report")
    );
    println!(
        "EQUAL_ROWCOUNT_MUTATION_PASS table={drill_table} mutated_id={target_id} \
         column={int_col} old_val={orig_val} new_val={new_val} \
         count_unchanged=true bounds_unchanged=true null_empty_counts_unchanged=true \
         snapshot_isolated=true matched=false fail_closed=true restored_digest_matched=true"
    );
}

#[derive(Debug, Clone, Serialize)]
struct SnapshotSemanticsReport {
    equal_snap_exit_code: Option<i32>,
    equal_snap_id_matched: bool,
    equal_snap_digest_mismatch: bool,
    equal_snap_bounds_unchanged: bool,
    equal_snap_restored_digest_matched: bool,
    equal_snap_stderr: String,
    unrelated_activity_exit_code: Option<i32>,
    unrelated_activity_behavior: &'static str,
    unrelated_activity_snapshot_mismatch: bool,
    unrelated_activity_bounds_mismatch: bool,
    unrelated_activity_digest_mismatch: bool,
    unrelated_activity_stderr: String,
    notes: &'static str,
    passed: bool,
}

fn verify_snapshot_semantics(cli: &CliArgs, conninfo: &str) {
    let exe = std::env::current_exe().expect("current executable path");
    let drill_dir = cli.output_dir.join("snapshot_semantics_drill");
    let _ = std::fs::remove_dir_all(&drill_dir);
    let drill_table = cli.drill_table.as_str();
    let (text_col, _) = drill_columns(drill_table);
    let split = compute_row_split(cli.profile, cli.rows);
    let drill_rows = split.count_for_table(drill_table);
    let fail_batch_index = if drill_rows / cli.batch_size >= 2 {
        2
    } else {
        1
    };
    assert!(
        drill_rows > cli.batch_size,
        "--rows {} with --batch-size {} leaves too few {drill_table} rows for snapshot semantics drill",
        cli.rows,
        cli.batch_size
    );

    // Part A: Mutate a migrated table AND force saved pg_snapshot_id == current post-mutation snapshot ID.
    // Proves resume does NOT rely solely on pg_current_snapshot() equality: source_digest_mismatch still exits 3.
    let eq_dir = drill_dir.join("equal_snap");
    let eq_int_dir = eq_dir.join("interrupted");
    let eq_res_dir = eq_dir.join("resumed");
    let eq_tgt_dir = eq_dir.join("target");
    let eq_ckpt_path = eq_dir.join("ckpt.json");
    let eq_mut_ckpt_path = eq_dir.join("ckpt_equal_snap.json");
    std::fs::create_dir_all(&eq_int_dir).expect("create eq_int_dir");
    std::fs::create_dir_all(&eq_res_dir).expect("create eq_res_dir");

    let mut cmd_a1 = Command::new(&exe);
    cmd_a1.args([
        "--profile",
        cli.profile.as_str(),
        "--drill-table",
        drill_table,
        "--rows",
        &cli.rows.to_string(),
        "--output-dir",
        eq_int_dir.to_str().expect("utf8 eq_int_dir"),
        "--target-dir",
        eq_tgt_dir.to_str().expect("utf8 eq_tgt_dir"),
        "--checkpoint",
        eq_ckpt_path.to_str().expect("utf8 eq_ckpt_path"),
        "--batch-size",
        &cli.batch_size.to_string(),
        "--read-chunk-size",
        &cli.read_chunk_size.to_string(),
        "--max-frame-bytes",
        &cli.max_frame_bytes.to_string(),
        "--strict-snapshot-check",
        "--fail-on-batch",
        &format!("{drill_table}:{fail_batch_index}"),
    ]);
    if !conninfo.is_empty() {
        cmd_a1.env("PG_CONNINFO", conninfo);
    }
    let out_a1 = cmd_a1.output().expect("spawn eq interrupt child");
    assert_eq!(
        out_a1.status.code(),
        Some(EXIT_SIMULATED_FAULT),
        "eq interrupt failed: {}",
        String::from_utf8_lossy(&out_a1.stderr)
    );
    let (ckpt_a, loaded_a) = load_or_new_checkpoint(&eq_ckpt_path);
    assert!(loaded_a, "eq checkpoint missing");
    let saved_digest = ckpt_a
        .source_digests
        .get(drill_table)
        .unwrap_or_else(|| panic!("saved {drill_table} digest"))
        .clone();

    let mut read_sess = PsqlSession::open(conninfo, true);
    let orig_raw = read_sess.query_raw(&format!(
        "SELECT CASE WHEN {text_col} IS NULL THEN 'N' ELSE 'T:' || {text_col} END \
         FROM public.{drill_table} WHERE id = 1;"
    ));
    let orig_encoded = orig_raw.trim_end_matches(['\r', '\n']).to_string();
    let (restore_sql, mutated_val) = if orig_encoded == "N" {
        ("NULL".to_string(), "w68-equal-snap-mutated")
    } else if let Some(orig_text) = orig_encoded.strip_prefix("T:") {
        let next = if orig_text == "w68-equal-snap-mutated" {
            "w68-equal-snap-mutated-alt"
        } else {
            "w68-equal-snap-mutated"
        };
        (quote_pg_literal(orig_text), next)
    } else {
        panic!("unexpected encoded {text_col} for id=1: {orig_encoded:?}");
    };
    drop(read_sess);

    run_psql_oneshot(
        conninfo,
        &format!(
            "UPDATE public.{drill_table} SET {text_col} = {} WHERE id = 1;",
            quote_pg_literal(mutated_val)
        ),
    );
    let mut snap_sess = PsqlSession::open(conninfo, true);
    let post_mut_snap_id = snap_sess
        .query_raw("SELECT pg_current_snapshot()::text;")
        .trim()
        .to_string();
    drop(snap_sess);

    // Copy checkpoint with pg_snapshot_id set to post-mutation snapshot ID while retaining pre-mutation source_digests.
    let mut ckpt_eq = ckpt_a;
    ckpt_eq.pg_snapshot_id = Some(post_mut_snap_id);
    atomic_write_json_fsync(&eq_mut_ckpt_path, &ckpt_eq).expect("write ckpt_equal_snap.json");

    let mut cmd_a2 = Command::new(&exe);
    cmd_a2.args([
        "--profile",
        cli.profile.as_str(),
        "--drill-table",
        drill_table,
        "--rows",
        &cli.rows.to_string(),
        "--output-dir",
        eq_res_dir.to_str().expect("utf8 eq_res_dir"),
        "--target-dir",
        eq_tgt_dir.to_str().expect("utf8 eq_tgt_dir"),
        "--checkpoint",
        eq_mut_ckpt_path.to_str().expect("utf8 eq_mut_ckpt_path"),
        "--batch-size",
        &cli.batch_size.to_string(),
        "--read-chunk-size",
        &cli.read_chunk_size.to_string(),
        "--max-frame-bytes",
        &cli.max_frame_bytes.to_string(),
        "--strict-snapshot-check",
    ]);
    if !conninfo.is_empty() {
        cmd_a2.env("PG_CONNINFO", conninfo);
    }
    let out_a2 = cmd_a2.output().expect("spawn eq resume child");
    let stderr_a2 = String::from_utf8_lossy(&out_a2.stderr).into_owned();
    let rc_a2 = out_a2.status.code();

    // Always restore drill_table.id = 1 before assertions.
    run_psql_oneshot(
        conninfo,
        &format!("UPDATE public.{drill_table} SET {text_col} = {restore_sql} WHERE id = 1;"),
    );
    let mut verify_sess = PsqlSession::open(conninfo, true);
    let restored_stats = stream_pg_table_stats(
        &mut verify_sess,
        table_spec_by_name(cli.profile, drill_table),
        cli.read_chunk_size,
    );
    drop(verify_sess);
    let equal_snap_restored_digest_matched =
        stats_to_source_digest(&restored_stats) == saved_digest;
    if !cli.keep_target {
        let _ = std::fs::remove_dir_all(&eq_tgt_dir);
    }

    let equal_snap_id_matched = !stderr_a2.contains("snapshot_mismatch");
    let equal_snap_digest_mismatch = stderr_a2.contains("source_digest_mismatch")
        && stderr_a2.contains(&format!("table={drill_table}"));
    let equal_snap_bounds_unchanged = !stderr_a2.contains("bounds_mismatch");

    // Part B: Concurrent unrelated PG16 write on a non-migrated table (advances global XID without touching migrated tables).
    let unrel_dir = drill_dir.join("unrelated_activity");
    let unrel_int_dir = unrel_dir.join("interrupted");
    let unrel_res_dir = unrel_dir.join("resumed");
    let unrel_tgt_dir = unrel_dir.join("target");
    let unrel_ckpt_path = unrel_dir.join("ckpt.json");
    std::fs::create_dir_all(&unrel_int_dir).expect("create unrel_int_dir");
    std::fs::create_dir_all(&unrel_res_dir).expect("create unrel_res_dir");

    run_psql_oneshot(
        conninfo,
        "DROP TABLE IF EXISTS public.w68_unrelated_heartbeat;\n\
         CREATE TABLE public.w68_unrelated_heartbeat (id BIGSERIAL PRIMARY KEY, note TEXT NOT NULL);",
    );

    let mut cmd_b1 = Command::new(&exe);
    cmd_b1.args([
        "--profile",
        cli.profile.as_str(),
        "--drill-table",
        drill_table,
        "--rows",
        &cli.rows.to_string(),
        "--output-dir",
        unrel_int_dir.to_str().expect("utf8 unrel_int_dir"),
        "--target-dir",
        unrel_tgt_dir.to_str().expect("utf8 unrel_tgt_dir"),
        "--checkpoint",
        unrel_ckpt_path.to_str().expect("utf8 unrel_ckpt_path"),
        "--batch-size",
        &cli.batch_size.to_string(),
        "--read-chunk-size",
        &cli.read_chunk_size.to_string(),
        "--max-frame-bytes",
        &cli.max_frame_bytes.to_string(),
        "--strict-snapshot-check",
        "--fail-on-batch",
        &format!("{drill_table}:{fail_batch_index}"),
    ]);
    if !conninfo.is_empty() {
        cmd_b1.env("PG_CONNINFO", conninfo);
    }
    let out_b1 = cmd_b1.output().expect("spawn unrel interrupt child");
    assert_eq!(
        out_b1.status.code(),
        Some(EXIT_SIMULATED_FAULT),
        "unrel interrupt failed: {}",
        String::from_utf8_lossy(&out_b1.stderr)
    );

    // Advance global PG16 XID by mutating ONLY the unrelated non-migrated table.
    run_psql_oneshot(
        conninfo,
        "INSERT INTO public.w68_unrelated_heartbeat (note) VALUES ('xid-advance-probe');",
    );

    let mut cmd_b2 = Command::new(&exe);
    cmd_b2.args([
        "--profile",
        cli.profile.as_str(),
        "--drill-table",
        drill_table,
        "--rows",
        &cli.rows.to_string(),
        "--output-dir",
        unrel_res_dir.to_str().expect("utf8 unrel_res_dir"),
        "--target-dir",
        unrel_tgt_dir.to_str().expect("utf8 unrel_tgt_dir"),
        "--checkpoint",
        unrel_ckpt_path.to_str().expect("utf8 unrel_ckpt_path"),
        "--batch-size",
        &cli.batch_size.to_string(),
        "--read-chunk-size",
        &cli.read_chunk_size.to_string(),
        "--max-frame-bytes",
        &cli.max_frame_bytes.to_string(),
        "--strict-snapshot-check",
    ]);
    if !conninfo.is_empty() {
        cmd_b2.env("PG_CONNINFO", conninfo);
    }
    let out_b2 = cmd_b2.output().expect("spawn unrel resume child");
    let stderr_b2 = String::from_utf8_lossy(&out_b2.stderr).into_owned();
    let rc_b2 = out_b2.status.code();

    // Always clean up synthetic unrelated table and temp target.
    run_psql_oneshot(
        conninfo,
        "DROP TABLE IF EXISTS public.w68_unrelated_heartbeat;",
    );
    if !cli.keep_target {
        let _ = std::fs::remove_dir_all(&unrel_tgt_dir);
    }

    let unrelated_snapshot_mismatch = stderr_b2.contains("snapshot_mismatch");
    let unrelated_bounds_mismatch = stderr_b2.contains("bounds_mismatch");
    let unrelated_digest_mismatch = stderr_b2.contains("source_digest_mismatch");

    let passed = rc_a2 == Some(EXIT_SOURCE_MUTATION)
        && stderr_a2.contains("SOURCE_MUTATION_DETECTED")
        && equal_snap_id_matched
        && equal_snap_digest_mismatch
        && equal_snap_bounds_unchanged
        && equal_snap_restored_digest_matched
        && rc_b2 == Some(EXIT_SOURCE_MUTATION)
        && stderr_b2.contains("SOURCE_MUTATION_DETECTED")
        && unrelated_snapshot_mismatch
        && !unrelated_bounds_mismatch
        && !unrelated_digest_mismatch;

    let report = SnapshotSemanticsReport {
        equal_snap_exit_code: rc_a2,
        equal_snap_id_matched,
        equal_snap_digest_mismatch,
        equal_snap_bounds_unchanged,
        equal_snap_restored_digest_matched,
        equal_snap_stderr: stderr_a2.trim().to_string(),
        unrelated_activity_exit_code: rc_b2,
        unrelated_activity_behavior: "conservative_cluster_wide_fail_closed",
        unrelated_activity_snapshot_mismatch: unrelated_snapshot_mismatch,
        unrelated_activity_bounds_mismatch: unrelated_bounds_mismatch,
        unrelated_activity_digest_mismatch: unrelated_digest_mismatch,
        unrelated_activity_stderr: stderr_b2.trim().to_string(),
        notes: "strict_snapshot_check checks pg_current_snapshot(), table bounds, and full per-table multiset SHA-256 independently. Migrated-table mutations fail closed with source_digest_mismatch even when pg_current_snapshot() matches identically. Unrelated XID-advancing commits on non-migrated tables conservatively fail closed with exit 3 (snapshot_mismatch only; bounds and digests unchanged).",
        passed,
    };
    atomic_write_json_fsync(
        &cli.output_dir.join("snapshot_semantics_report.json"),
        &report,
    )
    .expect("write snapshot_semantics_report.json");
    assert!(
        passed,
        "snapshot semantics drill failed: {}",
        serde_json::to_string(&report).expect("serialize snapshot semantics report")
    );
    println!(
        "SNAPSHOT_SEMANTICS_PASS equal_snap_exit_code={EXIT_SOURCE_MUTATION} \
         equal_snap_id_matched=true equal_snap_digest_mismatch=true \
         equal_snap_restored_digest_matched=true unrelated_exit_code={EXIT_SOURCE_MUTATION} \
         unrelated_behavior=conservative_cluster_wide_fail_closed \
         unrelated_snapshot_mismatch=true unrelated_bounds_mismatch=false \
         unrelated_digest_mismatch=false"
    );
}

#[derive(Debug, Clone, Serialize)]
struct SqlSemanticsParityReport {
    composite_unique_nulls_distinct_pg16_ok: bool,
    composite_unique_nulls_distinct_varta_ok: bool,
    composite_unique_non_null_dup_rejected_pg16: bool,
    composite_unique_non_null_dup_rejected_varta: bool,
    composite_fk_valid_and_match_simple_nulls_pg16_ok: bool,
    composite_fk_valid_and_match_simple_nulls_varta_ok: bool,
    composite_fk_orphan_rejected_pg16: bool,
    composite_fk_orphan_rejected_varta: bool,
    same_txn_parent_child_commit_and_rollback_pg16_ok: bool,
    same_txn_parent_child_commit_and_rollback_varta_ok: bool,
    self_ref_fk_root_child_orphan_pg16_ok: bool,
    self_ref_fk_root_child_orphan_varta_ok: bool,
    self_ref_fk_without_check_allows_self_ref_pg16: bool,
    self_ref_fk_without_check_allows_self_ref_varta: bool,
    self_ref_fk_with_check_rejects_self_ref_pg16: bool,
    self_ref_fk_with_check_rejects_self_ref_varta: bool,
    self_ref_delete_referenced_parent_rejected_pg16: bool,
    self_ref_delete_referenced_parent_rejected_varta: bool,
    passed: bool,
}

async fn verify_sql_semantics(cli: &CliArgs, conninfo: &str) {
    let cleanup_pg_sql = "DROP TABLE IF EXISTS public.w68_memberships, public.w68_tenants, \
        public.w68_employees_no_self, public.w68_employees, public.w68_uq_null_probe CASCADE;";
    let _ = run_psql_oneshot(conninfo, cleanup_pg_sql);

    let varta_dir = cli.output_dir.join("sql_semantics_varta_db");
    let _ = std::fs::remove_dir_all(&varta_dir);
    std::fs::create_dir_all(&varta_dir).expect("create sql_semantics_varta_db");

    let cfg = open_scale_adapter(&varta_dir, cli.max_frame_bytes);
    let adapter = ExperimentalEngineAdapter::open(cfg, AdapterBudgets::default())
        .await
        .expect("open varta-core for sql semantics");
    let pass = SecretString::new("w68-sql-sem-pass".to_string());
    adapter
        .bootstrap_owner("tester", &pass)
        .expect("bootstrap tester");
    let mut sess = adapter
        .open_session(
            Credentials {
                username: "tester".to_string(),
                password: pass,
            },
            None,
            None,
        )
        .await
        .expect("open tester session");

    // 1. Composite UNIQUE (a, b) with NULLs: PG16 vs VartaDB.
    run_psql_oneshot(
        conninfo,
        "CREATE TABLE public.w68_uq_null_probe (id BIGINT PRIMARY KEY, a BIGINT, b BIGINT, UNIQUE (a, b));",
    );
    let (pg_uq_ok, pg_uq_cnt, pg_uq_err) = run_psql_with_status(
        conninfo,
        "INSERT INTO public.w68_uq_null_probe (id, a, b) VALUES (1, 1, NULL);\n\
         INSERT INTO public.w68_uq_null_probe (id, a, b) VALUES (2, 1, NULL);\n\
         INSERT INTO public.w68_uq_null_probe (id, a, b) VALUES (3, NULL, NULL);\n\
         INSERT INTO public.w68_uq_null_probe (id, a, b) VALUES (4, NULL, NULL);\n\
         INSERT INTO public.w68_uq_null_probe (id, a, b) VALUES (5, NULL, 9);\n\
         INSERT INTO public.w68_uq_null_probe (id, a, b) VALUES (6, NULL, 9);\n\
         INSERT INTO public.w68_uq_null_probe (id, a, b) VALUES (7, 1, 2);\n\
         SELECT count(*) FROM public.w68_uq_null_probe;",
    );
    assert!(
        pg_uq_ok,
        "PG16 composite UNIQUE NULL inserts failed: {pg_uq_err}"
    );
    let composite_unique_nulls_distinct_pg16_ok = pg_uq_cnt.trim() == "7";
    let (pg_dup_ok, _, pg_dup_err) = run_psql_with_status(
        conninfo,
        "INSERT INTO public.w68_uq_null_probe (id, a, b) VALUES (8, 1, 2);",
    );
    let composite_unique_non_null_dup_rejected_pg16 = !pg_dup_ok && pg_dup_err.contains("23505");

    sess.execute_sql(
        "CREATE TABLE w68_uq_null_probe (_id TEXT PRIMARY KEY, id BIGINT NOT NULL, a BIGINT, b BIGINT, UNIQUE (a, b));",
        Params::new(),
    )
    .await
    .expect("create varta w68_uq_null_probe");
    let mut v_uq_ok = true;
    for stmt in [
        "INSERT INTO w68_uq_null_probe (_id, id, a, b) VALUES ('r1', 1, 1, NULL);",
        "INSERT INTO w68_uq_null_probe (_id, id, a, b) VALUES ('r2', 2, 1, NULL);",
        "INSERT INTO w68_uq_null_probe (_id, id, a, b) VALUES ('r3', 3, NULL, NULL);",
        "INSERT INTO w68_uq_null_probe (_id, id, a, b) VALUES ('r4', 4, NULL, NULL);",
        "INSERT INTO w68_uq_null_probe (_id, id, a, b) VALUES ('r5', 5, NULL, 9);",
        "INSERT INTO w68_uq_null_probe (_id, id, a, b) VALUES ('r6', 6, NULL, 9);",
        "INSERT INTO w68_uq_null_probe (_id, id, a, b) VALUES ('r7', 7, 1, 2);",
    ] {
        if sess.execute_sql(stmt, Params::new()).await.is_err() {
            v_uq_ok = false;
        }
    }
    let v_uq_rows = match sess
        .execute_sql("SELECT id FROM w68_uq_null_probe;", Params::new())
        .await
        .expect("select w68_uq_null_probe")
    {
        AdapterQueryResult::Rows { rows, .. } => rows.len(),
        other => panic!("unexpected rows result: {other:?}"),
    };
    let composite_unique_nulls_distinct_varta_ok = v_uq_ok && v_uq_rows == 7;
    let v_dup_err = sess
        .execute_sql(
            "INSERT INTO w68_uq_null_probe (_id, id, a, b) VALUES ('r8', 8, 1, 2);",
            Params::new(),
        )
        .await
        .err();
    let composite_unique_non_null_dup_rejected_varta =
        v_dup_err.is_some_and(|e| e.error_code() == ErrorCode::AlreadyExists);

    // 2. Composite FK (MATCH SIMPLE) & same-transaction parent+child insert/rollback.
    run_psql_oneshot(
        conninfo,
        "CREATE TABLE public.w68_tenants (tenant_id BIGINT NOT NULL, region TEXT NOT NULL, UNIQUE (tenant_id, region));\n\
         CREATE TABLE public.w68_memberships (id BIGINT PRIMARY KEY, tenant_id BIGINT, region TEXT, \
           FOREIGN KEY (tenant_id, region) REFERENCES public.w68_tenants (tenant_id, region));\n\
         INSERT INTO public.w68_tenants (tenant_id, region) VALUES (1, 'ap'), (2, 'us');",
    );
    let (pg_fk_ok, _, pg_fk_err) = run_psql_with_status(
        conninfo,
        "INSERT INTO public.w68_memberships (id, tenant_id, region) VALUES (10, 1, 'ap');\n\
         INSERT INTO public.w68_memberships (id, tenant_id, region) VALUES (11, 1, NULL);\n\
         INSERT INTO public.w68_memberships (id, tenant_id, region) VALUES (12, NULL, 'ap');\n\
         INSERT INTO public.w68_memberships (id, tenant_id, region) VALUES (13, NULL, NULL);",
    );
    assert!(
        pg_fk_ok,
        "PG16 composite FK valid/NULL inserts failed: {pg_fk_err}"
    );
    let (pg_fk_bad_ok, _, pg_fk_bad_err) = run_psql_with_status(
        conninfo,
        "INSERT INTO public.w68_memberships (id, tenant_id, region) VALUES (14, 1, 'eu');",
    );
    let composite_fk_orphan_rejected_pg16 = !pg_fk_bad_ok && pg_fk_bad_err.contains("23503");

    let (pg_stxn_ok, _, pg_stxn_err) = run_psql_with_status(
        conninfo,
        "BEGIN;\n\
         INSERT INTO public.w68_tenants (tenant_id, region) VALUES (3, 'jp');\n\
         INSERT INTO public.w68_memberships (id, tenant_id, region) VALUES (20, 3, 'jp');\n\
         COMMIT;",
    );
    let (pg_stxn_bad_ok, _, _) = run_psql_with_status(
        conninfo,
        "BEGIN;\n\
         INSERT INTO public.w68_tenants (tenant_id, region) VALUES (4, 'uk');\n\
         INSERT INTO public.w68_memberships (id, tenant_id, region) VALUES (21, 4, 'bad');\n\
         COMMIT;",
    );
    let pg_uk_count = run_psql_oneshot(
        conninfo,
        "SELECT count(*) FROM public.w68_tenants WHERE tenant_id = 4;",
    );
    let same_txn_parent_child_commit_and_rollback_pg16_ok =
        pg_stxn_ok && pg_stxn_err.is_empty() && !pg_stxn_bad_ok && pg_uk_count.trim() == "0";

    sess.execute_sql(
        "CREATE TABLE w68_tenants (_id TEXT PRIMARY KEY, tenant_id BIGINT NOT NULL, region TEXT NOT NULL, UNIQUE (tenant_id, region));",
        Params::new(),
    )
    .await
    .expect("create varta w68_tenants");
    sess.execute_sql(
        "CREATE TABLE w68_memberships (_id TEXT PRIMARY KEY, id BIGINT NOT NULL, tenant_id BIGINT, region TEXT, \
           FOREIGN KEY (tenant_id, region) REFERENCES w68_tenants (tenant_id, region));",
        Params::new(),
    )
    .await
    .expect("create varta w68_memberships");
    sess.execute_sql(
        "INSERT INTO w68_tenants (_id, tenant_id, region) VALUES ('t1', 1, 'ap');",
        Params::new(),
    )
    .await
    .expect("insert t1");
    sess.execute_sql(
        "INSERT INTO w68_tenants (_id, tenant_id, region) VALUES ('t2', 2, 'us');",
        Params::new(),
    )
    .await
    .expect("insert t2");
    let mut v_fk_ok = true;
    for stmt in [
        "INSERT INTO w68_memberships (_id, id, tenant_id, region) VALUES ('m10', 10, 1, 'ap');",
        "INSERT INTO w68_memberships (_id, id, tenant_id, region) VALUES ('m11', 11, 1, NULL);",
        "INSERT INTO w68_memberships (_id, id, tenant_id, region) VALUES ('m12', 12, NULL, 'ap');",
        "INSERT INTO w68_memberships (_id, id, tenant_id, region) VALUES ('m13', 13, NULL, NULL);",
    ] {
        if sess.execute_sql(stmt, Params::new()).await.is_err() {
            v_fk_ok = false;
        }
    }
    let composite_fk_orphan_rejected_varta = sess
        .execute_sql(
            "INSERT INTO w68_memberships (_id, id, tenant_id, region) VALUES ('m14', 14, 1, 'eu');",
            Params::new(),
        )
        .await
        .is_err();

    sess.begin(None).expect("begin varta stxn ok");
    sess.execute_sql(
        "INSERT INTO w68_tenants (_id, tenant_id, region) VALUES ('t3', 3, 'jp');",
        Params::new(),
    )
    .await
    .expect("insert t3");
    sess.execute_sql(
        "INSERT INTO w68_memberships (_id, id, tenant_id, region) VALUES ('m20', 20, 3, 'jp');",
        Params::new(),
    )
    .await
    .expect("insert m20");
    let v_stxn_ok = sess.commit().await.is_ok();

    sess.begin(None).expect("begin varta stxn bad");
    let _ = sess
        .execute_sql(
            "INSERT INTO w68_tenants (_id, tenant_id, region) VALUES ('t4', 4, 'uk');",
            Params::new(),
        )
        .await;
    let _ = sess
        .execute_sql(
            "INSERT INTO w68_memberships (_id, id, tenant_id, region) VALUES ('m21', 21, 4, 'bad');",
            Params::new(),
        )
        .await;
    let v_stxn_bad_res = sess.commit().await;
    if v_stxn_bad_res.is_err() {
        let _ = sess.rollback();
    }
    let v_uk_rows = match sess
        .execute_sql(
            "SELECT tenant_id FROM w68_tenants WHERE tenant_id = 4;",
            Params::new(),
        )
        .await
        .expect("check rolled back t4")
    {
        AdapterQueryResult::Rows { rows, .. } => rows.len(),
        other => panic!("unexpected rows result: {other:?}"),
    };
    let same_txn_parent_child_commit_and_rollback_varta_ok =
        v_stxn_ok && v_stxn_bad_res.is_err() && v_uk_rows == 0;

    // 3. Self-referential FK (without and with CHECK (manager_id <> id)) & delete protection.
    run_psql_oneshot(
        conninfo,
        "CREATE TABLE public.w68_employees (id BIGINT PRIMARY KEY, manager_id BIGINT REFERENCES public.w68_employees (id));\n\
         CREATE TABLE public.w68_employees_no_self (id BIGINT PRIMARY KEY, manager_id BIGINT REFERENCES public.w68_employees_no_self (id), CHECK (manager_id <> id));",
    );
    let (pg_emp_ok, _, pg_emp_err) = run_psql_with_status(
        conninfo,
        "BEGIN;\n\
         INSERT INTO public.w68_employees (id, manager_id) VALUES (1, NULL);\n\
         INSERT INTO public.w68_employees (id, manager_id) VALUES (2, 1);\n\
         COMMIT;",
    );
    assert!(pg_emp_ok, "PG16 self-ref root+child failed: {pg_emp_err}");
    let (pg_emp_orphan_ok, _, pg_emp_orphan_err) = run_psql_with_status(
        conninfo,
        "INSERT INTO public.w68_employees (id, manager_id) VALUES (99, 999);",
    );
    let self_ref_fk_root_child_orphan_pg16_ok =
        pg_emp_ok && !pg_emp_orphan_ok && pg_emp_orphan_err.contains("23503");
    let (pg_self_ok, _, _) = run_psql_with_status(
        conninfo,
        "INSERT INTO public.w68_employees (id, manager_id) VALUES (3, 3);",
    );
    let (pg_chk_root_ok, _, _) = run_psql_with_status(
        conninfo,
        "INSERT INTO public.w68_employees_no_self (id, manager_id) VALUES (1, NULL);",
    );
    let (pg_chk_self_ok, _, pg_chk_self_err) = run_psql_with_status(
        conninfo,
        "INSERT INTO public.w68_employees_no_self (id, manager_id) VALUES (3, 3);",
    );
    let self_ref_fk_with_check_rejects_self_ref_pg16 =
        pg_chk_root_ok && !pg_chk_self_ok && pg_chk_self_err.contains("23514");
    let (pg_del_mgr_ok, _, pg_del_mgr_err) =
        run_psql_with_status(conninfo, "DELETE FROM public.w68_employees WHERE id = 1;");
    let self_ref_delete_referenced_parent_rejected_pg16 =
        !pg_del_mgr_ok && pg_del_mgr_err.contains("23503");

    sess.execute_sql(
        "CREATE TABLE w68_employees (_id TEXT PRIMARY KEY, id BIGINT NOT NULL, manager_id BIGINT, UNIQUE (id), FOREIGN KEY (manager_id) REFERENCES w68_employees (id));",
        Params::new(),
    )
    .await
    .expect("create varta w68_employees");
    sess.execute_sql(
        "CREATE TABLE w68_employees_no_self (_id TEXT PRIMARY KEY, id BIGINT NOT NULL, manager_id BIGINT, UNIQUE (id), FOREIGN KEY (manager_id) REFERENCES w68_employees_no_self (id), CHECK (manager_id <> id));",
        Params::new(),
    )
    .await
    .expect("create varta w68_employees_no_self");
    sess.begin(None).expect("begin emp txn");
    sess.execute_sql(
        "INSERT INTO w68_employees (_id, id, manager_id) VALUES ('e1', 1, NULL);",
        Params::new(),
    )
    .await
    .expect("insert e1");
    sess.execute_sql(
        "INSERT INTO w68_employees (_id, id, manager_id) VALUES ('e2', 2, 1);",
        Params::new(),
    )
    .await
    .expect("insert e2");
    let v_emp_ok = sess.commit().await.is_ok();
    let v_emp_orphan_rejected = sess
        .execute_sql(
            "INSERT INTO w68_employees (_id, id, manager_id) VALUES ('e99', 99, 999);",
            Params::new(),
        )
        .await
        .is_err();
    let self_ref_fk_root_child_orphan_varta_ok = v_emp_ok && v_emp_orphan_rejected;
    let self_ref_fk_without_check_allows_self_ref_varta = sess
        .execute_sql(
            "INSERT INTO w68_employees (_id, id, manager_id) VALUES ('e3', 3, 3);",
            Params::new(),
        )
        .await
        .is_ok();
    let v_chk_root_ok = sess
        .execute_sql(
            "INSERT INTO w68_employees_no_self (_id, id, manager_id) VALUES ('e1', 1, NULL);",
            Params::new(),
        )
        .await
        .is_ok();
    let v_chk_self_rejected = sess
        .execute_sql(
            "INSERT INTO w68_employees_no_self (_id, id, manager_id) VALUES ('e3', 3, 3);",
            Params::new(),
        )
        .await
        .is_err();
    let self_ref_fk_with_check_rejects_self_ref_varta = v_chk_root_ok && v_chk_self_rejected;
    let self_ref_delete_referenced_parent_rejected_varta = sess
        .execute_sql("DELETE FROM w68_employees WHERE id = 1;", Params::new())
        .await
        .is_err();

    let _ = sess.logout();
    adapter.engine().shutdown_and_wait().await;
    let _ = run_psql_oneshot(conninfo, cleanup_pg_sql);
    if !cli.keep_target {
        let _ = std::fs::remove_dir_all(&varta_dir);
    }

    let passed = composite_unique_nulls_distinct_pg16_ok
        && composite_unique_nulls_distinct_varta_ok
        && composite_unique_non_null_dup_rejected_pg16
        && composite_unique_non_null_dup_rejected_varta
        && pg_fk_ok
        && v_fk_ok
        && composite_fk_orphan_rejected_pg16
        && composite_fk_orphan_rejected_varta
        && same_txn_parent_child_commit_and_rollback_pg16_ok
        && same_txn_parent_child_commit_and_rollback_varta_ok
        && self_ref_fk_root_child_orphan_pg16_ok
        && self_ref_fk_root_child_orphan_varta_ok
        && pg_self_ok
        && self_ref_fk_without_check_allows_self_ref_varta
        && self_ref_fk_with_check_rejects_self_ref_pg16
        && self_ref_fk_with_check_rejects_self_ref_varta
        && self_ref_delete_referenced_parent_rejected_pg16
        && self_ref_delete_referenced_parent_rejected_varta;

    let report = SqlSemanticsParityReport {
        composite_unique_nulls_distinct_pg16_ok,
        composite_unique_nulls_distinct_varta_ok,
        composite_unique_non_null_dup_rejected_pg16,
        composite_unique_non_null_dup_rejected_varta,
        composite_fk_valid_and_match_simple_nulls_pg16_ok: pg_fk_ok,
        composite_fk_valid_and_match_simple_nulls_varta_ok: v_fk_ok,
        composite_fk_orphan_rejected_pg16,
        composite_fk_orphan_rejected_varta,
        same_txn_parent_child_commit_and_rollback_pg16_ok,
        same_txn_parent_child_commit_and_rollback_varta_ok,
        self_ref_fk_root_child_orphan_pg16_ok,
        self_ref_fk_root_child_orphan_varta_ok,
        self_ref_fk_without_check_allows_self_ref_pg16: pg_self_ok,
        self_ref_fk_without_check_allows_self_ref_varta,
        self_ref_fk_with_check_rejects_self_ref_pg16,
        self_ref_fk_with_check_rejects_self_ref_varta,
        self_ref_delete_referenced_parent_rejected_pg16,
        self_ref_delete_referenced_parent_rejected_varta,
        passed,
    };
    atomic_write_json_fsync(&cli.output_dir.join("sql_semantics_report.json"), &report)
        .expect("write sql_semantics_report.json");
    assert!(
        passed,
        "SQL semantics parity check failed: {}",
        serde_json::to_string(&report).expect("serialize sql semantics report")
    );
    println!(
        "SQL_SEMANTICS_PG16_PARITY_PASS composite_unique_nulls_distinct=true \
         composite_fk_match_simple=true same_txn_parent_child=true \
         self_ref_fk=true self_ref_check_parity=true delete_protection=true"
    );
}

#[allow(clippy::field_reassign_with_default)]
fn open_scale_adapter_with_key(
    target_dir: &Path,
    max_frame_bytes: usize,
    encryption_key: EncryptionKey,
) -> EngineConfig {
    assert_eq!(
        DiskConfig::default().max_frame_bytes,
        DEFAULT_MAX_FRAME_BYTES,
        "DiskConfig::default().max_frame_bytes must equal 16 MiB (16777216)"
    );
    let mut cfg = EngineConfig::default();
    cfg.durability = DurabilityMode::Disk {
        data_dir: target_dir.to_path_buf(),
        disk_config: DiskConfig {
            encryption_key: Some(encryption_key),
            max_frame_bytes,
            ..DiskConfig::default()
        },
    };
    cfg.durable_security_catalog = true;
    cfg.lifecycle_config.auto_maintenance = true;
    cfg.lifecycle_config.maintenance_interval_ms = 500;
    cfg.lifecycle_config.checkpoint_wal_bytes_threshold = 32 * 1024 * 1024;
    cfg.exec_limits.max_result_rows = 100_000;
    cfg
}

fn open_scale_adapter(target_dir: &Path, max_frame_bytes: usize) -> EngineConfig {
    open_scale_adapter_with_key(
        target_dir,
        max_frame_bytes,
        EncryptionKey::from_bytes([0x67u8; 32]),
    )
}

#[allow(clippy::field_reassign_with_default)]
fn open_uncheckpointed_scale_adapter_with_key(
    target_dir: &Path,
    max_frame_bytes: usize,
    encryption_key: EncryptionKey,
) -> EngineConfig {
    let mut cfg = open_scale_adapter_with_key(target_dir, max_frame_bytes, encryption_key);
    cfg.lifecycle_config.auto_maintenance = false;
    cfg.lifecycle_config.checkpoint_wal_bytes_threshold = u64::MAX;
    cfg
}

fn verify_chunked_checkpoints(target_dir: &Path, max_frame_bytes: usize) -> ChunkedCheckpointStats {
    let mut chunk_files = 0usize;
    let mut index_files = 0usize;
    let mut max_file_bytes = 0u64;
    let mut total_bytes = 0u64;
    for entry in std::fs::read_dir(target_dir)
        .expect("read target_dir for checkpoint inspection")
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("ckpt_") && name.ends_with(".vdb") {
            let len = entry.metadata().expect("ckpt metadata").len();
            assert!(
                len <= max_frame_bytes as u64,
                "checkpoint artifact '{name}' ({len} bytes) exceeded max_frame_bytes ({max_frame_bytes})"
            );
            if name.ends_with(".idx.vdb") {
                index_files += 1;
            } else if name.contains("_c") {
                chunk_files += 1;
            }
            if len > max_file_bytes {
                max_file_bytes = len;
            }
            total_bytes += len;
        }
    }
    assert!(
        index_files >= 1 && chunk_files >= 1,
        "expected chunked live checkpoint files (index_files={index_files}, chunk_files={chunk_files}) in {target_dir:?}"
    );
    ChunkedCheckpointStats {
        chunk_files,
        index_files,
        max_file_bytes,
        total_bytes,
    }
}

async fn ensure_schema(session: &mut AdapterSession, profile: AppProfile) {
    for spec in active_table_specs(profile) {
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

fn query_pg_sequence_last(psql: &mut PsqlSession, seq_name: &str) -> Option<i64> {
    let seq_lit = quote_pg_literal(seq_name);
    let raw = psql.query_raw(&format!(
        "SELECT COALESCE(last_value::text, '') FROM pg_sequences \
         WHERE schemaname = 'public' AND sequencename = {seq_lit};"
    ));
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.parse::<i64>().expect("sequence last_value"))
}

fn pg_standalone_seq_last(psql: &mut PsqlSession) -> i64 {
    query_pg_sequence_last(psql, STANDALONE_SEQ_NAME).expect("standalone sequence last_value")
}

async fn query_varta_nextval(session: &mut AdapterSession, seq_name: &str) -> i64 {
    let res = session
        .execute_sql(&format!("SELECT nextval('{seq_name}');"), Params::new())
        .await
        .unwrap_or_else(|e| panic!("nextval('{seq_name}') failed: {e}"));
    match res {
        AdapterQueryResult::Rows { rows, .. } => match rows[0].values().next() {
            Some(Value::Int(v)) => *v,
            other => panic!("unexpected nextval('{seq_name}') value: {other:?}"),
        },
        other => panic!("unexpected nextval('{seq_name}') output: {other:?}"),
    }
}

fn build_fresh_post_sequences(
    psql: &mut PsqlSession,
    profile: AppProfile,
    target_max_ids: &BTreeMap<String, Option<i64>>,
) -> Vec<SequenceReconciliation> {
    let specs = active_table_specs(profile);
    let mut out = Vec::with_capacity(specs.len() + usize::from(has_standalone_seq(profile)));
    for spec in specs {
        let seq_name = format!("{}_id_seq", spec.name);
        let pg_last = query_pg_sequence_last(psql, &seq_name);
        let tgt_max = target_max_ids.get(spec.name).copied().flatten();
        let high_water = pg_last.into_iter().chain(tgt_max).max();
        let expected_next = high_water.unwrap_or(0) + 1;
        out.push(SequenceReconciliation {
            sequence_name: seq_name,
            table: Some(spec.name.to_string()),
            column: Some("id".to_string()),
            expected_next,
            increment_by: 1,
            target_max_value: tgt_max,
            migrated: true,
            collision_free: tgt_max.is_none_or(|m| expected_next > m),
        });
    }
    if has_standalone_seq(profile) {
        let pg_audit_last = pg_standalone_seq_last(psql);
        out.push(SequenceReconciliation {
            sequence_name: STANDALONE_SEQ_NAME.to_string(),
            table: None,
            column: None,
            expected_next: pg_audit_last + 5,
            increment_by: 5,
            target_max_value: None,
            migrated: true,
            collision_free: true,
        });
    }
    out
}

async fn verify_post_rollback_sequences(
    psql: &mut PsqlSession,
    session: &mut AdapterSession,
    profile: AppProfile,
    source_bounds: &BTreeMap<String, TableSnapshotBounds>,
) -> Vec<PostRollbackSequenceCheck> {
    let specs = active_table_specs(profile);
    let mut checks = Vec::with_capacity(specs.len() + usize::from(has_standalone_seq(profile)));
    for spec in specs {
        let seq_name = format!("{}_id_seq", spec.name);
        let expected_max = source_bounds[spec.name].max_id;
        let expected_next = expected_max.unwrap_or(0) + 1;
        let pg_last = query_pg_sequence_last(psql, &seq_name);
        assert_eq!(
            pg_last, expected_max,
            "PG16 source sequence '{seq_name}' drifted during cutover/rollback"
        );
        let first = query_varta_nextval(session, &seq_name).await;
        let second = query_varta_nextval(session, &seq_name).await;
        let matched = first == expected_next && second == expected_next + 1;
        assert!(
            matched,
            "post-rollback sequence '{seq_name}' continuation mismatch: expected {expected_next}->{}, got {first}->{second}",
            expected_next + 1
        );
        // Restore sequence back to exact post-rollback continuation value after verification.
        recreate_sequence(session, &seq_name, expected_next, 1).await;
        checks.push(PostRollbackSequenceCheck {
            sequence_name: seq_name,
            expected_next,
            first_nextval: first,
            second_nextval: second,
            increment_by: 1,
            pg_source_last_value: pg_last,
            matched,
        });
    }
    if has_standalone_seq(profile) {
        let pg_audit_last = pg_standalone_seq_last(psql);
        assert_eq!(
            pg_audit_last,
            STANDALONE_SEQ_EXPECTED_NEXT - 5,
            "PG16 standalone sequence '{STANDALONE_SEQ_NAME}' drifted during cutover/rollback"
        );
        let expected_audit_next = STANDALONE_SEQ_EXPECTED_NEXT + 5;
        let first_audit = query_varta_nextval(session, STANDALONE_SEQ_NAME).await;
        let second_audit = query_varta_nextval(session, STANDALONE_SEQ_NAME).await;
        let audit_matched =
            first_audit == expected_audit_next && second_audit == expected_audit_next + 5;
        assert!(
            audit_matched,
            "post-rollback standalone sequence '{STANDALONE_SEQ_NAME}' mismatch: expected {expected_audit_next}->{}, got {first_audit}->{second_audit}",
            expected_audit_next + 5
        );
        recreate_sequence(session, STANDALONE_SEQ_NAME, expected_audit_next, 5).await;
        checks.push(PostRollbackSequenceCheck {
            sequence_name: STANDALONE_SEQ_NAME.to_string(),
            expected_next: expected_audit_next,
            first_nextval: first_audit,
            second_nextval: second_audit,
            increment_by: 5,
            pg_source_last_value: Some(pg_audit_last),
            matched: audit_matched,
        });
    }
    println!(
        "POST_ROLLBACK_SEQUENCE_PASS profile={} sequences_checked={} all_matched=true",
        profile.as_str(),
        checks.len()
    );
    checks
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

#[derive(Debug, Clone, Default)]
struct StreamStats {
    rows: usize,
    max_id: Option<i64>,
    null_text_cells: u64,
    empty_text_cells: u64,
    digest: MultisetDigest,
}

fn stats_to_source_digest(stats: &StreamStats) -> TableSourceDigest {
    TableSourceDigest {
        row_count: stats.rows,
        sha256: stats.digest.finalize_hex(),
        null_text_cells: stats.null_text_cells,
        empty_text_cells: stats.empty_text_cells,
    }
}

fn stream_all_pg_digests(
    psql: &mut PsqlSession,
    profile: AppProfile,
    chunk_size: usize,
) -> BTreeMap<String, TableSourceDigest> {
    let mut out = BTreeMap::new();
    for spec in active_table_specs(profile) {
        let stats = stream_pg_table_stats(psql, spec, chunk_size);
        out.insert(spec.name.to_string(), stats_to_source_digest(&stats));
    }
    out
}

fn reconcile_table_parity(
    table: &str,
    src_stats: &StreamStats,
    tgt_stats: &StreamStats,
    batches_migrated: usize,
) -> (TableTelemetry, TableReconciliation) {
    let src_sha = src_stats.digest.finalize_hex();
    let tgt_sha = tgt_stats.digest.finalize_hex();
    let matched = src_stats.rows == tgt_stats.rows
        && src_sha == tgt_sha
        && src_stats.null_text_cells == tgt_stats.null_text_cells
        && src_stats.empty_text_cells == tgt_stats.empty_text_cells;
    let tel = TableTelemetry {
        table: table.to_string(),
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
    };
    let rec = TableReconciliation {
        table: table.to_string(),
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
    };
    (tel, rec)
}

fn ensure_reconciliation_passed(tables: &[TableTelemetry]) -> Result<(), String> {
    let mut errs = Vec::new();
    for t in tables {
        if !t.matched || t.source_sha256 != t.target_sha256 {
            errs.push(format!(
                "table={} src_rows={} tgt_rows={} src_sha256={} tgt_sha256={} \
                 nulls={}/{} empties={}/{} matched={}",
                t.table,
                t.source_rows,
                t.target_rows,
                t.source_sha256,
                t.target_sha256,
                t.source_null_text_cells,
                t.target_null_text_cells,
                t.source_empty_text_cells,
                t.target_empty_text_cells,
                t.matched
            ));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

async fn run_corrupted_target_probe(
    session: &mut AdapterSession,
    profile: AppProfile,
    src_stats: &StreamStats,
    chunk_size: usize,
) -> bool {
    let (probe_table, probe_col) = profile.default_corrupted_probe_target();
    let probe_spec = table_spec_by_name(profile, probe_table);
    let orig_res = session
        .execute_sql(
            &format!("SELECT {probe_col} FROM {probe_table} WHERE id = 1;"),
            Params::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("read original {probe_table}.{probe_col}: {e}"));
    let orig_val = match orig_res {
        AdapterQueryResult::Rows { rows, .. } => match rows[0].get(probe_col) {
            Some(Value::Int(v)) => *v,
            other => panic!("unexpected {probe_col} value: {other:?}"),
        },
        other => panic!("unexpected {probe_col} query result: {other:?}"),
    };
    let corrupted_val = if orig_val <= 1 { 2 } else { orig_val - 1 };

    // Corrupt exactly 1 target cell while leaving row count and CHECK constraint valid.
    session
        .execute_sql(
            &format!("UPDATE {probe_table} SET {probe_col} = {corrupted_val} WHERE id = 1;"),
            Params::new(),
        )
        .await
        .expect("inject single-cell target corruption");
    let corrupted_tgt = stream_varta_table_stats(session, probe_spec, chunk_size).await;
    let (probe_tel, _) = reconcile_table_parity(probe_table, src_stats, &corrupted_tgt, 0);
    let fail_closed = ensure_reconciliation_passed(std::slice::from_ref(&probe_tel)).is_err();

    // Always restore the mutated target cell and verify full parity returns.
    session
        .execute_sql(
            &format!("UPDATE {probe_table} SET {probe_col} = {orig_val} WHERE id = 1;"),
            Params::new(),
        )
        .await
        .expect("restore corrupted target cell");
    let restored_tgt = stream_varta_table_stats(session, probe_spec, chunk_size).await;
    let (restored_tel, _) = reconcile_table_parity(probe_table, src_stats, &restored_tgt, 0);

    assert_eq!(
        probe_tel.source_rows, probe_tel.target_rows,
        "corrupted-target probe must keep row count identical"
    );
    assert_ne!(
        probe_tel.source_sha256, probe_tel.target_sha256,
        "corrupted-target probe must change target SHA-256"
    );
    assert!(
        !probe_tel.matched && fail_closed,
        "corrupted-target probe must return matched=false and fail closed"
    );
    assert!(
        restored_tel.matched && ensure_reconciliation_passed(&[restored_tel]).is_ok(),
        "restoring corrupted target cell must recover exact source-target parity"
    );
    println!(
        "CORRUPTED_TARGET_PROBE_PASS table={probe_table} mutated_id=1 column={probe_col} \
         old_val={orig_val} new_val={corrupted_val} rows_unchanged=true matched=false \
         fail_closed=true restored_matched=true"
    );
    true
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
    let t0 = Instant::now();
    let mut next_progress = 100_000usize;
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
        if stats.rows >= next_progress {
            let elapsed_s = t0.elapsed().as_secs_f64().max(0.001);
            println!(
                "RECON_PROGRESS source=pg16 table={} rows={} elapsed_s={elapsed_s:.2} \
                 rows_per_s={:.1}",
                spec.name,
                stats.rows,
                (stats.rows as f64) / elapsed_s
            );
            let _ = std::io::stdout().flush();
            next_progress = (stats.rows / 100_000 + 1) * 100_000;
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
    let t0 = Instant::now();
    let mut next_progress = 100_000usize;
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
                stats.max_id = Some(stats.max_id.map_or(*id, |m| m.max(*id)));
            }
            let mut lr = LogicalRow::new();
            for col in spec.columns {
                let v = r.get(col.name).unwrap_or(&Value::Null);
                lr.insert(col.name.to_string(), value_to_canonical_cell(v));
            }
            record_row_stats(&mut stats, spec, &lr);
        }
        if stats.rows >= next_progress {
            let elapsed_s = t0.elapsed().as_secs_f64().max(0.001);
            println!(
                "RECON_PROGRESS source=vartadb table={} rows={} elapsed_s={elapsed_s:.2} \
                 rows_per_s={:.1}",
                spec.name,
                stats.rows,
                (stats.rows as f64) / elapsed_s
            );
            let _ = std::io::stdout().flush();
            next_progress = (stats.rows / 100_000 + 1) * 100_000;
        }
    }
    stats
}

async fn run_negative_constraint_probes(session: &mut AdapterSession, profile: AppProfile) {
    if has_beebly(profile) {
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
    }

    if has_pi3(profile) {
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
    }

    if has_beebly(profile) {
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
    psql: &mut PsqlSession,
    session: &mut AdapterSession,
    source_bounds: &BTreeMap<String, TableSnapshotBounds>,
    pre_recon: &ReconciliationReport,
) -> (bool, String, bool, bool, Vec<PostRollbackSequenceCheck>) {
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

    let backup_ckpt_path = backup_dir.join("checkpoint.pre_cutover.json");
    let backup_recon_path = backup_dir.join("reconciliation.pre_cutover.json");
    let backup_ckpt_sha = sha256_hex(&std::fs::read(&backup_ckpt_path).expect("read backup ckpt"));
    assert_eq!(
        backup_ckpt_sha, prepared.checkpoint_sha256,
        "pre-cutover checkpoint backup SHA-256 mismatch"
    );
    let backup_recon: ReconciliationReport =
        serde_json::from_slice(&std::fs::read(&backup_recon_path).expect("read backup recon"))
            .expect("parse backup recon");
    assert!(backup_recon.passed, "backup reconciliation must be passing");
    for (pre_t, bak_t) in pre_recon.tables.iter().zip(backup_recon.tables.iter()) {
        assert_eq!(pre_t.table, bak_t.table);
        assert_eq!(pre_t.source_sha256, bak_t.source_sha256);
        assert_eq!(pre_t.target_sha256, bak_t.target_sha256);
    }

    let active = execute_cutover(&manifest_path).expect("execute_cutover");
    assert_eq!(active.state, CutoverState::CutoverActive);

    // Post-cutover identity inserts on active profile tables (omit id & _id).
    let expected_room_id = if has_pi3(cli.profile) {
        let next_id = source_bounds["pi3_rooms"].max_id.unwrap_or(0) + 1;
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
                assert_eq!(rows[0].get("id"), Some(&Value::Int(next_id)));
            }
            other => panic!("unexpected room result: {other:?}"),
        }
        Some(next_id)
    } else {
        None
    };

    let expected_link_id = if has_beebly(cli.profile) {
        let next_id = source_bounds["beebly_links"].max_id.unwrap_or(0) + 1;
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
                assert_eq!(rows[0].get("id"), Some(&Value::Int(next_id)));
            }
            other => panic!("unexpected link result: {other:?}"),
        }
        Some(next_id)
    } else {
        None
    };

    // Build real live post-cutover reconciliation snapshot (PG16 untouched, +1 target row per active app).
    let mut post_tables = Vec::new();
    let mut post_target_max_ids = BTreeMap::new();
    let mut all_post_matched = true;
    for spec in active_table_specs(cli.profile) {
        let src_stats = stream_pg_table_stats(psql, spec, cli.read_chunk_size);
        let tgt_stats = stream_varta_table_stats(session, spec, cli.read_chunk_size).await;
        post_target_max_ids.insert(spec.name.to_string(), tgt_stats.max_id);
        let (tel, rec) = reconcile_table_parity(spec.name, &src_stats, &tgt_stats, 0);
        if !tel.matched {
            all_post_matched = false;
        }
        post_tables.push(rec);
    }
    assert!(
        !all_post_matched,
        "post-cutover target writes must diverge from untouched pre-cutover source"
    );
    let post_sequences = build_fresh_post_sequences(psql, cli.profile, &post_target_max_ids);
    let post_recon = ReconciliationReport {
        passed: all_post_matched,
        tables: post_tables,
        sequences: post_sequences,
    };

    // Negative rollback check: tampered source checksum must fail closed.
    let mut tampered = post_recon.clone();
    tampered.tables[0].source_sha256 = "0".repeat(64);
    assert!(matches!(
        execute_rollback(&manifest_path, &tampered, "must fail"),
        Err(MigrateError::Cutover(_))
    ));

    // Positive rollback drill against live untouched source.
    let rolled = execute_rollback(
        &manifest_path,
        &post_recon,
        "wave72 trackk synthetic post-cutover failure rollback verification",
    )
    .expect("execute_rollback");
    assert_eq!(rolled.state, CutoverState::RolledBack);
    assert_eq!(
        rolled.active_write_endpoint,
        "pg://synthetic-pg16.local/scale"
    );
    assert!(rolled.source_verified_untouched_on_rollback);
    if let Some(next_id) = expected_room_id {
        assert_eq!(rolled.post_cutover_delta_tables.get("pi3_rooms"), Some(&1));
        session
            .execute_sql(
                &format!("DELETE FROM pi3_rooms WHERE id = {next_id};"),
                Params::new(),
            )
            .await
            .expect("rollback delete pi3_rooms post-cutover row");
        recreate_sequence(session, "pi3_rooms_id_seq", next_id, 1).await;
    }
    if let Some(next_id) = expected_link_id {
        assert_eq!(
            rolled.post_cutover_delta_tables.get("beebly_links"),
            Some(&1)
        );
        session
            .execute_sql(
                &format!("DELETE FROM beebly_links WHERE id = {next_id};"),
                Params::new(),
            )
            .await
            .expect("rollback delete beebly_links post-cutover row");
        recreate_sequence(session, "beebly_links_id_seq", next_id, 1).await;
    }

    // Verify full live source-target checksum reconciliation matches exact pre-cutover state.
    let mut post_rollback_tables = Vec::new();
    for (spec, pre_t) in active_table_specs(cli.profile)
        .iter()
        .zip(pre_recon.tables.iter())
    {
        assert_eq!(spec.name, pre_t.table);
        let src_stats = stream_pg_table_stats(psql, spec, cli.read_chunk_size);
        let tgt_stats = stream_varta_table_stats(session, spec, cli.read_chunk_size).await;
        let (tel, _) = reconcile_table_parity(spec.name, &src_stats, &tgt_stats, 0);
        assert_eq!(
            tel.source_sha256, pre_t.source_sha256,
            "source SHA-256 drifted after rollback on {}",
            spec.name
        );
        assert_eq!(
            tel.target_sha256, pre_t.target_sha256,
            "target SHA-256 did not return to pre-cutover state after rollback on {}",
            spec.name
        );
        post_rollback_tables.push(tel);
    }
    ensure_reconciliation_passed(&post_rollback_tables)
        .expect("post-rollback full checksum reconciliation must pass");
    let backup_ckpt_sha_after =
        sha256_hex(&std::fs::read(&backup_ckpt_path).expect("re-read backup ckpt"));
    assert_eq!(
        backup_ckpt_sha_after, prepared.checkpoint_sha256,
        "pre-cutover checkpoint backup altered during rollback"
    );

    // Fresh runtime sequence continuation check across all active sequences after rollback.
    let post_rollback_seq_checks =
        verify_post_rollback_sequences(psql, session, cli.profile, source_bounds).await;

    println!(
        "CUTOVER_ROLLBACK_PASS final_state={:?} backup_verified=true \
         negative_tampered_source_rejected=true post_rollback_reconciled=true \
         post_rollback_sequences_verified=true tables_verified={}",
        rolled.state,
        post_rollback_tables.len()
    );
    (
        true,
        format!("{:?}", rolled.state),
        true,
        true,
        post_rollback_seq_checks,
    )
}

struct PostCkptPitrPending {
    pre_cutover_seq: u64,
    checkpoint_commit_seq: Option<u64>,
    pre_cutover_wal_seq: Option<u64>,
    pre_cutover_commit_seq_verified: Option<bool>,
    pre_cutover_frames_copied: Option<u64>,
    forensic_wal_seq: Option<u64>,
    forensic_commit_seq_verified: Option<bool>,
    forensic_frames_copied: Option<u64>,
    rollback_endpoint_matches_source: bool,
    restored_commit_seq: u64,
    vdbk_v2_manifest_sha256: Option<String>,
    wrong_key_rejected: bool,
    zero_seq_rejected: bool,
    pre_ckpt_boundary_rejected: Option<bool>,
    future_seq_rejected: bool,
    corrupt_manifest_rejected: bool,
    manifest_vdb_tamper_rejected: bool,
    source_drift_rejected: bool,
    pre_bak_dir: PathBuf,
    forensic_dir: PathBuf,
    restore_dir: PathBuf,
    started_at: Instant,
}

struct PostCkptPitrCheck {
    pre_cutover_seq: u64,
    checkpoint_commit_seq: Option<u64>,
    pre_cutover_wal_seq: Option<u64>,
    pre_cutover_commit_seq_verified: Option<bool>,
    pre_cutover_frames_copied: Option<u64>,
    forensic_wal_seq: Option<u64>,
    forensic_commit_seq_verified: Option<bool>,
    forensic_frames_copied: Option<u64>,
    rollback_endpoint_matches_source: bool,
    restored_commit_seq: u64,
    restored_latest_commit_seq: u64,
    vdbk_v2_manifest_sha256: Option<String>,
    wrong_key_rejected: bool,
    zero_seq_rejected: bool,
    pre_ckpt_boundary_rejected: Option<bool>,
    future_seq_rejected: bool,
    corrupt_manifest_rejected: bool,
    manifest_vdb_tamper_rejected: bool,
    source_drift_rejected: bool,
    security_catalog_wrong_pw_rejected: bool,
    sequences_verified: bool,
    negative_constraints_passed: bool,
    duplicate_pk_idempotent_passed: bool,
    restored_reconciliation_passed: bool,
    post_cutover_row_absent: bool,
    restore_verified: bool,
    started_at: Instant,
}

fn copy_vdbk_with_tampered_manifest(
    src_vdbk_dir: &Path,
    dst_vdbk_dir: &Path,
) -> std::io::Result<()> {
    if dst_vdbk_dir.exists() {
        std::fs::remove_dir_all(dst_vdbk_dir)?;
    }
    std::fs::create_dir_all(dst_vdbk_dir)?;
    let mut found_manifest = false;
    for entry in std::fs::read_dir(src_vdbk_dir)? {
        let entry = entry?;
        let src_path = entry.path();
        if !src_path.is_file() {
            continue;
        }
        let name = entry.file_name();
        let dst_path = dst_vdbk_dir.join(&name);
        if name == "manifest.vdb" {
            let mut bytes = std::fs::read(&src_path)?;
            assert!(
                !bytes.is_empty(),
                "manifest.vdb must be non-empty before tamper test"
            );
            let flip_idx = if bytes.len() >= 2 { bytes.len() - 2 } else { 0 };
            bytes[flip_idx] ^= 0x5A;
            std::fs::write(&dst_path, &bytes)?;
            found_manifest = true;
        } else if std::fs::hard_link(&src_path, &dst_path).is_err() {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    assert!(found_manifest, "src_vdbk_dir missing manifest.vdb");
    Ok(())
}

async fn count_varta_rows(session: &mut AdapterSession, table: &str) -> i64 {
    let res = session
        .execute_sql(
            &format!("SELECT COUNT(*) AS c FROM {table};"),
            Params::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("COUNT(*) on '{table}' failed: {e}"));
    match res {
        AdapterQueryResult::Rows { rows, .. } => match rows[0].values().next() {
            Some(Value::Int(c)) => *c,
            other => panic!("unexpected COUNT(*) value for '{table}': {other:?}"),
        },
        other => panic!("unexpected COUNT(*) result for '{table}': {other:?}"),
    }
}

async fn verify_duplicate_pk_and_idempotency(
    psql: &mut PsqlSession,
    session: &mut AdapterSession,
    profile: AppProfile,
) -> bool {
    let spec = &active_table_specs(profile)[0];
    let sample_rows = fetch_pg_batch(psql, spec, 0, 1);
    assert!(
        !sample_rows.is_empty(),
        "expected at least 1 PG16 row in '{}' for duplicate-PK/idempotency check",
        spec.name
    );
    let obj = sample_rows[0].as_object().expect("json row object");
    let id = obj["id"].as_i64().expect("row id");
    let count_before = count_varta_rows(session, spec.name).await;

    let col_names: Vec<&str> = std::iter::once("_id")
        .chain(spec.columns.iter().map(|c| c.name))
        .collect();
    let placeholders: Vec<String> = (1..=col_names.len()).map(|n| format!("${n}")).collect();
    let strict_insert_sql = format!(
        "INSERT INTO {} ({}) VALUES ({});",
        spec.name,
        col_names.join(", "),
        placeholders.join(", ")
    );

    let build_params = |pk: String| {
        let mut params = Params::new();
        params.insert("1".to_string(), Value::String(pk));
        for (idx, col) in spec.columns.iter().enumerate() {
            let jv = obj.get(col.name).unwrap_or(&JsonValue::Null);
            let val = json_to_value(jv, col.kind);
            params.insert((idx + 2).to_string(), val);
        }
        params
    };

    // 1. Duplicate primary key (_id) without ON CONFLICT must fail closed.
    let dup_pk_res = session
        .execute_sql(
            &strict_insert_sql,
            build_params(format!("pk:{}:{id}", spec.name)),
        )
        .await;
    let dup_pk_rejected = dup_pk_res.is_err();
    assert!(
        dup_pk_rejected,
        "duplicate primary key insert on '{}' id={id} must fail closed after PITR restore",
        spec.name
    );

    // 2. Duplicate unique `id` with fresh `_id` must fail closed (proves UNIQUE INDEX survived PITR).
    let dup_id_res = session
        .execute_sql(
            &strict_insert_sql,
            build_params(format!("probe-pitr-dup-id:{}:{id}", spec.name)),
        )
        .await;
    let dup_id_rejected = dup_id_res.is_err();
    assert!(
        dup_id_rejected,
        "duplicate unique id index insert on '{}' id={id} must fail closed after PITR restore",
        spec.name
    );

    // 3. Idempotent re-insert via ON CONFLICT (_id) DO NOTHING must succeed without changing row count.
    let _ = insert_batch(session, spec, &sample_rows).await;
    let count_after = count_varta_rows(session, spec.name).await;
    let idempotent_ok = count_before == count_after;
    assert!(
        idempotent_ok,
        "idempotent ON CONFLICT (_id) DO NOTHING changed row count on '{}': before={count_before} after={count_after}",
        spec.name
    );

    dup_pk_rejected && dup_id_rejected && idempotent_ok
}

async fn insert_post_cutover_pitr_rows(session: &mut AdapterSession, profile: AppProfile) {
    if has_pi3(profile) {
        let mut pr = Params::new();
        pr.insert(
            "1".to_string(),
            Value::String("ROOM-POST-CUTOVER-PITR".to_string()),
        );
        pr.insert(
            "2".to_string(),
            Value::String("Post Cutover PITR".to_string()),
        );
        pr.insert("3".to_string(), Value::Int(1));
        pr.insert("4".to_string(), Value::Int(12));
        pr.insert("5".to_string(), Value::Bool(true));
        pr.insert(
            "6".to_string(),
            Value::Timestamp(Timestamp::parse_rfc3339("2026-07-02T00:00:00Z").unwrap()),
        );
        session
            .execute_sql(
                "INSERT INTO pi3_rooms \
                 (room_code, display_name, floor_num, capacity, is_active, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6);",
                pr,
            )
            .await
            .expect("post-cutover PITR pi3_rooms insert");
    }
    if has_beebly(profile) {
        let mut pl = Params::new();
        pl.insert(
            "1".to_string(),
            Value::String("syn-post-cutover-pitr".to_string()),
        );
        pl.insert(
            "2".to_string(),
            Value::String("https://synthetic.example/post-pitr".to_string()),
        );
        pl.insert("3".to_string(), Value::Bool(true));
        pl.insert("4".to_string(), Value::Int(100));
        pl.insert(
            "5".to_string(),
            Value::Timestamp(Timestamp::parse_rfc3339("2026-07-02T00:00:00Z").unwrap()),
        );
        session
            .execute_sql(
                "INSERT INTO beebly_links \
                 (slug, target_url, is_enabled, click_limit, created_at) \
                 VALUES ($1, $2, $3, $4, $5);",
                pl,
            )
            .await
            .expect("post-cutover PITR beebly_links insert");
    }
}

async fn run_pitr_post_ckpt_restore_check(
    cli: &CliArgs,
    psql: &mut PsqlSession,
    session: &mut AdapterSession,
    pre_recon: &ReconciliationReport,
) -> PostCkptPitrPending {
    let t0 = Instant::now();
    let pre_bak_dir = cli.output_dir.join("pitr_post_ckpt_pre_backup");
    let forensic_dir = cli.output_dir.join("pitr_post_ckpt_forensic_vdbk");
    let restore_dir = cli.output_dir.join("pitr_post_ckpt_restore_db");
    let neg_dir = cli.output_dir.join("pitr_post_ckpt_neg_db");
    let manifest_path = cli.output_dir.join("pitr_post_ckpt_cutover_manifest.json");
    let tampered_manifest_path = cli
        .output_dir
        .join("pitr_post_ckpt_cutover_manifest_tampered.json");
    for dir in [&pre_bak_dir, &forensic_dir, &restore_dir, &neg_dir] {
        let _ = std::fs::remove_dir_all(dir);
    }
    let _ = std::fs::remove_file(&manifest_path);
    let _ = std::fs::remove_file(&tampered_manifest_path);

    let bak_key = EncryptionKey::from_bytes([0x72u8; 32]);
    let wrong_key = EncryptionKey::from_bytes([0xEEu8; 32]);
    let restore_key = EncryptionKey::from_bytes([0x73u8; 32]);
    let cutover_id = format!("w76-trackd-{}-post-ckpt-pitr", cli.profile.as_str());

    let prepared = prepare_cutover_with_vdbk_backup(
        session,
        PitrCutoverConfig {
            cutover_id: &cutover_id,
            source_endpoint: "pg://synthetic-pg16.local/scale",
            target_endpoint: "vartadb://scale-target.local/db",
            checkpoint_path: &cli.checkpoint,
            pre_cutover_backup_dir: &pre_bak_dir,
            manifest_path: &manifest_path,
            backup_key: &bak_key,
        },
        pre_recon,
    )
    .await
    .expect("prepare_cutover_with_vdbk_backup (post-ckpt)");
    assert!(
        prepared.vdbk_v2_backup_verified,
        "post-ckpt VDBK v2 backup must be verified"
    );
    let pre_seq = prepared
        .pre_cutover_seq
        .expect("prepared post-ckpt pre_cutover_seq must be present");
    assert_eq!(prepared.rollback_target_commit_seq, Some(pre_seq));
    assert!(
        prepared.pre_cutover_wal_seq.is_some(),
        "prepared post-ckpt pre_cutover_wal_seq must be present"
    );
    assert_eq!(
        prepared.pre_cutover_commit_seq_verified,
        Some(true),
        "prepared post-ckpt pre_cutover_commit_seq_verified must be Some(true)"
    );
    assert!(
        prepared.pre_cutover_frames_copied.is_some(),
        "prepared post-ckpt pre_cutover_frames_copied must be present"
    );
    assert_eq!(
        prepared.production_migration_authorization,
        PRODUCTION_MIGRATION_STATUS
    );
    assert_eq!(
        prepared.sessions_management_status,
        SESSIONS_MANAGEMENT_STATUS
    );

    let active = execute_cutover(&manifest_path).expect("execute_cutover (post-ckpt PITR)");
    assert_eq!(active.state, CutoverState::CutoverActive);

    insert_post_cutover_pitr_rows(session, cli.profile).await;
    assert!(
        session.metrics().latest_commit_seq > pre_seq,
        "post-cutover write must advance CommitSeq beyond pre_cutover_seq={pre_seq}"
    );

    let mut post_tables = Vec::new();
    let mut post_target_max_ids = BTreeMap::new();
    let mut all_post_matched = true;
    for spec in active_table_specs(cli.profile) {
        let src_stats = stream_pg_table_stats(psql, spec, cli.read_chunk_size);
        let tgt_stats = stream_varta_table_stats(session, spec, cli.read_chunk_size).await;
        post_target_max_ids.insert(spec.name.to_string(), tgt_stats.max_id);
        let (tel, rec) = reconcile_table_parity(spec.name, &src_stats, &tgt_stats, 0);
        if !tel.matched {
            all_post_matched = false;
        }
        post_tables.push(rec);
    }
    assert!(
        !all_post_matched,
        "post-cutover target writes must diverge from untouched source before PITR rollback"
    );
    let post_sequences = build_fresh_post_sequences(psql, cli.profile, &post_target_max_ids);
    let post_recon = ReconciliationReport {
        passed: all_post_matched,
        tables: post_tables,
        sequences: post_sequences,
    };

    // Negative control A: wrong backup key fails closed without hitting post-ckpt WAL gap.
    let wrong_res = execute_rollback_with_pitr(
        session,
        PitrRollbackConfig {
            manifest_path: &manifest_path,
            target_db_dir: &cli.target_dir,
            forensic_backup_dir: None,
            pitr_restore_dir: &neg_dir,
            pitr_restore_source: PitrRestoreSource::PreCutoverVdbkBackup,
            backup_key: &wrong_key,
            restore_key: &restore_key,
            reason: "w73 post-ckpt wrong key negative control",
        },
        &post_recon,
    )
    .await;
    let wrong_key_rejected = matches!(
        &wrong_res,
        Err(MigrateError::Cutover(msg)) if !msg.contains("expected 1, got")
    ) && !neg_dir.exists();
    assert!(
        wrong_key_rejected,
        "wrong backup key must fail closed on decryption, got: {wrong_res:?}"
    );

    // Negative control C: corrupt/tampered VDBK v2 manifest SHA-256 fails closed.
    let mut tampered_manifest: CutoverManifest =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read post-ckpt manifest"))
            .expect("parse post-ckpt manifest");
    tampered_manifest.vdbk_v2_manifest_sha256 = Some("f".repeat(64));
    atomic_write_json_fsync(&tampered_manifest_path, &tampered_manifest)
        .expect("write tampered post-ckpt manifest");
    let corrupt_res = execute_rollback_with_pitr(
        session,
        PitrRollbackConfig {
            manifest_path: &tampered_manifest_path,
            target_db_dir: &cli.target_dir,
            forensic_backup_dir: None,
            pitr_restore_dir: &neg_dir,
            pitr_restore_source: PitrRestoreSource::PreCutoverVdbkBackup,
            backup_key: &bak_key,
            restore_key: &restore_key,
            reason: "w73 post-ckpt corrupt manifest sha negative control",
        },
        &post_recon,
    )
    .await;
    let _ = std::fs::remove_file(&tampered_manifest_path);
    let corrupt_manifest_rejected = matches!(
        &corrupt_res,
        Err(MigrateError::Cutover(msg)) if msg.contains("tampered")
    ) && !neg_dir.exists();
    assert!(
        corrupt_manifest_rejected,
        "tampered VDBK v2 manifest SHA-256 must fail closed, got: {corrupt_res:?}"
    );

    // Negative control D: source drift (tampered source_sha256) fails closed before rollback.
    let mut drifted_src = post_recon.clone();
    drifted_src.tables[0].source_sha256 = "0".repeat(64);
    let drift_res = execute_rollback_with_pitr(
        session,
        PitrRollbackConfig {
            manifest_path: &manifest_path,
            target_db_dir: &cli.target_dir,
            forensic_backup_dir: None,
            pitr_restore_dir: &neg_dir,
            pitr_restore_source: PitrRestoreSource::PreCutoverVdbkBackup,
            backup_key: &bak_key,
            restore_key: &restore_key,
            reason: "w73 post-ckpt source drift negative control",
        },
        &drifted_src,
    )
    .await;
    let source_drift_rejected = matches!(
        &drift_res,
        Err(MigrateError::Cutover(msg)) if msg.contains("source database changed")
    ) && !neg_dir.exists();
    assert!(
        source_drift_rejected,
        "source drift must fail closed before rollback, got: {drift_res:?}"
    );

    // Negative control B1: target_commit_seq == 0 fails closed with InvalidQuery (ADR-0040 §5).
    let pre_vdbk_dir = pre_bak_dir.join("vdbk_v2");
    let zero_res = restore_pitr_to_commit_seq(
        &pre_vdbk_dir,
        &neg_dir,
        Some(&bak_key),
        Some(&restore_key),
        0,
        false,
    );
    let zero_seq_rejected =
        matches!(zero_res, Err(ref e) if e.code == ErrorCode::InvalidQuery) && !neg_dir.exists();
    assert!(
        zero_seq_rejected,
        "target_commit_seq=0 must fail closed with InvalidQuery (ADR-0040), got: {zero_res:?}"
    );

    // Negative control B2: future commit_seq fails closed with NotFound without creating restore dir.
    let future_res = restore_pitr_to_commit_seq(
        &pre_vdbk_dir,
        &neg_dir,
        Some(&bak_key),
        Some(&restore_key),
        pre_seq.saturating_add(999),
        false,
    );
    let future_seq_rejected =
        matches!(future_res, Err(ref e) if e.code == ErrorCode::NotFound) && !neg_dir.exists();
    assert!(
        future_seq_rejected,
        "future commit_seq must fail closed with NotFound on post-ckpt backup, got: {future_res:?}"
    );

    // Negative control B3: invalid pre-checkpoint boundary (0 < target < checkpoint_commit_seq).
    let pre_ckpt_boundary_rejected = if let Some(ckpt_cs) =
        prepared.pre_cutover_checkpoint_commit_seq
    {
        if ckpt_cs > 1 {
            let below_floor = ckpt_cs - 1;
            let pre_ckpt_res = restore_pitr_to_commit_seq(
                &pre_vdbk_dir,
                &neg_dir,
                Some(&bak_key),
                Some(&restore_key),
                below_floor,
                false,
            );
            let rejected = matches!(pre_ckpt_res, Err(ref e) if e.code == ErrorCode::NotFound)
                && !neg_dir.exists();
            assert!(
                rejected,
                "pre-checkpoint target CommitSeq({below_floor}) < checkpoint_commit_seq({ckpt_cs}) must fail closed with NotFound, got: {pre_ckpt_res:?}"
            );
            Some(rejected)
        } else {
            None
        }
    } else {
        None
    };

    // Negative control C2: direct on-disk vdbk_v2/manifest.vdb tamper on a copied backup dir.
    let tampered_vdbk_dir = cli.output_dir.join("pitr_post_ckpt_tampered_vdbk");
    copy_vdbk_with_tampered_manifest(&pre_vdbk_dir, &tampered_vdbk_dir)
        .expect("copy post-ckpt vdbk_v2 dir with tampered manifest.vdb");
    let vdb_tamper_res = restore_pitr_to_commit_seq(
        &tampered_vdbk_dir,
        &neg_dir,
        Some(&bak_key),
        Some(&restore_key),
        pre_seq,
        false,
    );
    let _ = std::fs::remove_dir_all(&tampered_vdbk_dir);
    let manifest_vdb_tamper_rejected = vdb_tamper_res.is_err() && !neg_dir.exists();
    assert!(
        manifest_vdb_tamper_rejected,
        "direct on-disk vdbk_v2/manifest.vdb tamper must fail closed, got: {vdb_tamper_res:?}"
    );

    // Positive RC11 ADR-0040 post-checkpoint targeted PITR rollback on the real checkpointed
    // migration DB: forensic VDBK v2 backup + restore_pitr_to_commit_seq back to exact pre_seq.
    let rollback = execute_rollback_with_pitr(
        session,
        PitrRollbackConfig {
            manifest_path: &manifest_path,
            target_db_dir: &cli.target_dir,
            forensic_backup_dir: Some(&forensic_dir),
            pitr_restore_dir: &restore_dir,
            pitr_restore_source: PitrRestoreSource::ForensicVdbkBackup,
            backup_key: &bak_key,
            restore_key: &restore_key,
            reason: "w76 trackd rc11 post-checkpoint ADR-0040 PITR rollback verification",
        },
        &post_recon,
    )
    .await
    .expect("execute_rollback_with_pitr (post-ckpt ADR-0040)");
    assert_eq!(rollback.restored_commit_seq, pre_seq);
    assert_eq!(rollback.manifest.state, CutoverState::RolledBack);
    assert!(rollback.manifest.pitr_restore_verified);
    assert_eq!(rollback.manifest.pitr_restored_commit_seq, Some(pre_seq));
    assert_eq!(rollback.manifest.rollback_target_commit_seq, Some(pre_seq));
    let rollback_endpoint_matches_source = rollback.manifest.active_write_endpoint
        == rollback.manifest.source_endpoint
        && rollback.manifest.source_endpoint == "pg://synthetic-pg16.local/scale";
    assert!(
        rollback_endpoint_matches_source,
        "post-ckpt rollback active_write_endpoint ({}) must match source_endpoint ({})",
        rollback.manifest.active_write_endpoint, rollback.manifest.source_endpoint
    );
    assert!(
        rollback.manifest.pre_cutover_wal_seq.is_some(),
        "post-ckpt rollback manifest pre_cutover_wal_seq must be present"
    );
    assert_eq!(
        rollback.manifest.pre_cutover_commit_seq_verified,
        Some(true),
        "post-ckpt rollback manifest pre_cutover_commit_seq_verified must be Some(true)"
    );
    assert!(
        rollback.manifest.pre_cutover_frames_copied.is_some(),
        "post-ckpt rollback manifest pre_cutover_frames_copied must be present"
    );
    assert!(
        rollback.manifest.forensic_wal_seq.is_some(),
        "post-ckpt rollback manifest forensic_wal_seq must be present"
    );
    assert_eq!(
        rollback.manifest.forensic_commit_seq_verified,
        Some(true),
        "post-ckpt rollback manifest forensic_commit_seq_verified must be Some(true)"
    );
    assert!(
        rollback.manifest.forensic_frames_copied.is_some(),
        "post-ckpt rollback manifest forensic_frames_copied must be present"
    );
    assert!(matches!(
        rollback.manifest.post_cutover_txns_preserved_or_isolated,
        Some(PostCutoverTxnDisposition::IsolatedToForensicVdbkBackup { .. })
    ));
    let after_manifest: CutoverManifest =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("re-read post-ckpt manifest"))
            .expect("re-parse post-ckpt manifest");
    assert_eq!(
        after_manifest.state,
        CutoverState::RolledBack,
        "post-ckpt ADR-0040 PITR rollback must persist RolledBack state"
    );

    PostCkptPitrPending {
        pre_cutover_seq: pre_seq,
        checkpoint_commit_seq: rollback.manifest.pre_cutover_checkpoint_commit_seq,
        pre_cutover_wal_seq: rollback.manifest.pre_cutover_wal_seq,
        pre_cutover_commit_seq_verified: rollback.manifest.pre_cutover_commit_seq_verified,
        pre_cutover_frames_copied: rollback.manifest.pre_cutover_frames_copied,
        forensic_wal_seq: rollback.manifest.forensic_wal_seq,
        forensic_commit_seq_verified: rollback.manifest.forensic_commit_seq_verified,
        forensic_frames_copied: rollback.manifest.forensic_frames_copied,
        rollback_endpoint_matches_source,
        restored_commit_seq: rollback.restored_commit_seq,
        vdbk_v2_manifest_sha256: prepared.vdbk_v2_manifest_sha256,
        wrong_key_rejected,
        zero_seq_rejected,
        pre_ckpt_boundary_rejected,
        future_seq_rejected,
        corrupt_manifest_rejected,
        manifest_vdb_tamper_rejected,
        source_drift_rejected,
        pre_bak_dir,
        forensic_dir,
        restore_dir,
        started_at: t0,
    }
}

async fn verify_post_ckpt_pitr_restored_db(
    cli: &CliArgs,
    psql: &mut PsqlSession,
    source_bounds: &BTreeMap<String, TableSnapshotBounds>,
    pre_recon: &ReconciliationReport,
    pending: PostCkptPitrPending,
) -> PostCkptPitrCheck {
    let restore_key = EncryptionKey::from_bytes([0x73u8; 32]);
    let budgets = AdapterBudgets {
        max_rows: 100_000,
        query_timeout: Duration::from_secs(120),
        ..AdapterBudgets::default()
    };
    let rst_cfg = open_uncheckpointed_scale_adapter_with_key(
        &pending.restore_dir,
        cli.max_frame_bytes,
        restore_key,
    );
    let rst_adapter = ExperimentalEngineAdapter::open(rst_cfg, budgets)
        .await
        .expect("reopen post-checkpoint ADR-0040 PITR-restored encrypted DB");

    // Security catalog survival check (negative wrong-password auth rejection without re-bootstrap).
    let wrong_pw_res = rst_adapter
        .open_session(
            Credentials {
                username: "migrator".to_string(),
                password: SecretString::new("wrong-pitr-pass".to_string()),
            },
            None,
            None,
        )
        .await;
    let security_catalog_wrong_pw_rejected = wrong_pw_res.is_err();
    assert!(
        security_catalog_wrong_pw_rejected,
        "wrong password must be rejected by restored security catalog without re-bootstrap"
    );

    let mut rst_sess = rst_adapter
        .open_session(
            Credentials {
                username: "migrator".to_string(),
                password: SecretString::new("scale-mig-pass".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("open session on post-ckpt PITR-restored DB without re-bootstrap");
    // Verify latest_commit_seq BEFORE any probe writes.
    let restored_latest_commit_seq = rst_sess.metrics().latest_commit_seq;
    assert_eq!(
        restored_latest_commit_seq, pending.pre_cutover_seq,
        "post-ckpt PITR-restored DB latest_commit_seq must equal pre_cutover_seq before probe writes"
    );

    let mut restored_telemetry = Vec::new();
    for (spec, pre_t) in active_table_specs(cli.profile)
        .iter()
        .zip(pre_recon.tables.iter())
    {
        assert_eq!(spec.name, pre_t.table);
        let src_stats = stream_pg_table_stats(psql, spec, cli.read_chunk_size);
        let tgt_stats = stream_varta_table_stats(&mut rst_sess, spec, cli.read_chunk_size).await;
        let (tel, _) = reconcile_table_parity(spec.name, &src_stats, &tgt_stats, 0);
        assert_eq!(
            tel.source_sha256, pre_t.source_sha256,
            "source SHA-256 drifted during post-ckpt PITR verify on {}",
            spec.name
        );
        assert_eq!(
            tel.target_sha256, pre_t.target_sha256,
            "post-ckpt PITR-restored target SHA-256 mismatch on {}",
            spec.name
        );
        restored_telemetry.push(tel);
    }
    let restored_reconciliation_passed = ensure_reconciliation_passed(&restored_telemetry).is_ok();
    assert!(
        restored_reconciliation_passed,
        "post-ckpt PITR-restored reconciliation must match pre-cutover snapshot"
    );

    let room_absent = if has_pi3(cli.profile) {
        match rst_sess
            .execute_sql(
                "SELECT id FROM pi3_rooms WHERE room_code = 'ROOM-POST-CUTOVER-PITR';",
                Params::new(),
            )
            .await
            .expect("verify post-cutover PITR room absent after post-ckpt restore")
        {
            AdapterQueryResult::Rows { rows, .. } => rows.is_empty(),
            other => panic!("unexpected result checking pi3_rooms post-cutover row: {other:?}"),
        }
    } else {
        true
    };
    let link_absent = if has_beebly(cli.profile) {
        match rst_sess
            .execute_sql(
                "SELECT id FROM beebly_links WHERE slug = 'syn-post-cutover-pitr';",
                Params::new(),
            )
            .await
            .expect("verify post-cutover PITR link absent after post-ckpt restore")
        {
            AdapterQueryResult::Rows { rows, .. } => rows.is_empty(),
            other => panic!("unexpected result checking beebly_links post-cutover row: {other:?}"),
        }
    } else {
        true
    };
    let post_cutover_row_absent = room_absent && link_absent;
    assert!(
        post_cutover_row_absent,
        "post-cutover row must be absent after post-ckpt ADR-0040 restore_pitr_to_commit_seq rollback"
    );

    // Explicit sequence verification (beebly_audit_seq is at STANDALONE_SEQ_EXPECTED_NEXT + 5
    // both with and without --run-cutover-drill: step 4 consumes 5010, and step 5 restores to 5015).
    let seq_checks =
        verify_post_rollback_sequences(psql, &mut rst_sess, cli.profile, source_bounds).await;
    let sequences_verified = !seq_checks.is_empty() && seq_checks.iter().all(|c| c.matched);
    assert!(
        sequences_verified,
        "post-ckpt PITR-restored sequences verification failed"
    );

    // Explicit index/constraint negative probes & duplicate-PK/unique-index/idempotency check.
    run_negative_constraint_probes(&mut rst_sess, cli.profile).await;
    let negative_constraints_passed = true;
    let duplicate_pk_idempotent_passed =
        verify_duplicate_pk_and_idempotency(psql, &mut rst_sess, cli.profile).await;
    assert!(
        duplicate_pk_idempotent_passed,
        "post-ckpt PITR-restored duplicate-PK/unique-index/idempotency check failed"
    );

    let _ = rst_sess.logout();
    rst_adapter.engine().shutdown_and_wait().await;
    if !cli.keep_target {
        let _ = std::fs::remove_dir_all(&pending.pre_bak_dir);
        let _ = std::fs::remove_dir_all(&pending.forensic_dir);
        let _ = std::fs::remove_dir_all(&pending.restore_dir);
    }

    let restore_verified = pending.restored_commit_seq == pending.pre_cutover_seq
        && restored_latest_commit_seq == pending.pre_cutover_seq
        && security_catalog_wrong_pw_rejected
        && sequences_verified
        && negative_constraints_passed
        && duplicate_pk_idempotent_passed
        && restored_reconciliation_passed
        && post_cutover_row_absent;
    assert!(
        restore_verified,
        "post-ckpt ADR-0040 PITR restore verification failed"
    );
    println!(
        "POST_CKPT_PITR_RESTORE_PASS profile={} pre_cutover_seq={} restored_seq={} \
         checkpoint_commit_seq={:?} contract=ADR-0040 wrong_key_rejected={} zero_seq_rejected={} \
         pre_ckpt_boundary_rejected={:?} future_seq_rejected={} corrupt_manifest_rejected={} \
         manifest_vdb_tamper_rejected={} source_drift_rejected={} \
         security_catalog_wrong_pw_rejected={} sequences_verified={} \
         negative_constraints_passed={} duplicate_pk_idempotent_passed={} \
         restored_reconciled={} post_cutover_row_absent={} tables_verified={}",
        cli.profile.as_str(),
        pending.pre_cutover_seq,
        pending.restored_commit_seq,
        pending.checkpoint_commit_seq,
        pending.wrong_key_rejected,
        pending.zero_seq_rejected,
        pending.pre_ckpt_boundary_rejected,
        pending.future_seq_rejected,
        pending.corrupt_manifest_rejected,
        pending.manifest_vdb_tamper_rejected,
        pending.source_drift_rejected,
        security_catalog_wrong_pw_rejected,
        sequences_verified,
        negative_constraints_passed,
        duplicate_pk_idempotent_passed,
        restored_reconciliation_passed,
        post_cutover_row_absent,
        restored_telemetry.len()
    );

    PostCkptPitrCheck {
        pre_cutover_seq: pending.pre_cutover_seq,
        checkpoint_commit_seq: pending.checkpoint_commit_seq,
        pre_cutover_wal_seq: pending.pre_cutover_wal_seq,
        pre_cutover_commit_seq_verified: pending.pre_cutover_commit_seq_verified,
        pre_cutover_frames_copied: pending.pre_cutover_frames_copied,
        forensic_wal_seq: pending.forensic_wal_seq,
        forensic_commit_seq_verified: pending.forensic_commit_seq_verified,
        forensic_frames_copied: pending.forensic_frames_copied,
        rollback_endpoint_matches_source: pending.rollback_endpoint_matches_source,
        restored_commit_seq: pending.restored_commit_seq,
        restored_latest_commit_seq,
        vdbk_v2_manifest_sha256: pending.vdbk_v2_manifest_sha256,
        wrong_key_rejected: pending.wrong_key_rejected,
        zero_seq_rejected: pending.zero_seq_rejected,
        pre_ckpt_boundary_rejected: pending.pre_ckpt_boundary_rejected,
        future_seq_rejected: pending.future_seq_rejected,
        corrupt_manifest_rejected: pending.corrupt_manifest_rejected,
        manifest_vdb_tamper_rejected: pending.manifest_vdb_tamper_rejected,
        source_drift_rejected: pending.source_drift_rejected,
        security_catalog_wrong_pw_rejected,
        sequences_verified,
        negative_constraints_passed,
        duplicate_pk_idempotent_passed,
        restored_reconciliation_passed,
        post_cutover_row_absent,
        restore_verified,
        started_at: pending.started_at,
    }
}

fn pg_batch_to_stream_stats(spec: &TableSpec, batch: &[JsonValue]) -> StreamStats {
    let mut stats = StreamStats::default();
    for row in batch {
        let obj = row.as_object().expect("json row object");
        let id = obj["id"].as_i64().expect("row id");
        stats.max_id = Some(stats.max_id.map_or(id, |m| m.max(id)));
        let mut lr = LogicalRow::new();
        for col in spec.columns {
            let jv = obj.get(col.name).unwrap_or(&JsonValue::Null);
            let val = json_to_value(jv, col.kind);
            lr.insert(col.name.to_string(), value_to_canonical_cell(&val));
        }
        record_row_stats(&mut stats, spec, &lr);
    }
    stats
}

async fn run_uncheckpointed_pitr_cutover_drill(
    cli: &CliArgs,
    psql: &mut PsqlSession,
    post_ckpt: PostCkptPitrCheck,
) -> PitrCutoverDrillReport {
    let sibling_db_dir = cli.output_dir.join("pitr_unckpt_sibling_db");
    let pre_bak_dir = cli.output_dir.join("pitr_pre_cutover_backup");
    let forensic_dir = cli.output_dir.join("pitr_forensic_vdbk");
    let restore_dir = cli.output_dir.join("pitr_restored_db");
    let neg_dir = cli.output_dir.join("pitr_neg_db");
    let sibling_ckpt_path = cli.output_dir.join("pitr_unckpt_sibling_ckpt.json");
    let manifest_path = cli.output_dir.join("pitr_cutover_manifest.json");
    let tampered_manifest_path = cli.output_dir.join("pitr_cutover_manifest_tampered.json");
    for dir in [
        &sibling_db_dir,
        &pre_bak_dir,
        &forensic_dir,
        &restore_dir,
        &neg_dir,
    ] {
        let _ = std::fs::remove_dir_all(dir);
    }
    for file in [&sibling_ckpt_path, &manifest_path, &tampered_manifest_path] {
        let _ = std::fs::remove_file(file);
    }

    let db_key = EncryptionKey::from_bytes([0x67u8; 32]);
    let bak_key = EncryptionKey::from_bytes([0x72u8; 32]);
    let wrong_key = EncryptionKey::from_bytes([0xEEu8; 32]);
    let restore_key = EncryptionKey::from_bytes([0x73u8; 32]);
    let cutover_id = format!("w76-trackd-{}-vdbk-pitr", cli.profile.as_str());
    let pass = SecretString::new("scale-mig-pass".to_string());
    let budgets = AdapterBudgets {
        max_rows: 100_000,
        query_timeout: Duration::from_secs(120),
        ..AdapterBudgets::default()
    };

    let sibling_cfg =
        open_uncheckpointed_scale_adapter_with_key(&sibling_db_dir, cli.max_frame_bytes, db_key);
    let sibling_adapter = ExperimentalEngineAdapter::open(sibling_cfg, budgets)
        .await
        .expect("open uncheckpointed sibling encrypted varta-core");
    sibling_adapter
        .bootstrap_owner("migrator", &pass)
        .expect("bootstrap owner on uncheckpointed sibling DB");
    let mut sess = sibling_adapter
        .open_session(
            Credentials {
                username: "migrator".to_string(),
                password: pass,
            },
            None,
            None,
        )
        .await
        .expect("open session on uncheckpointed sibling DB");

    ensure_schema(&mut sess, cli.profile).await;

    let specs = active_table_specs(cli.profile);
    let mut src_stats_by_table: BTreeMap<String, StreamStats> = BTreeMap::new();
    let mut sibling_rows_seeded = 0usize;
    let mut sibling_seq_reports = Vec::new();
    for spec in specs {
        let batch = fetch_pg_batch(psql, spec, 0, UNCKPT_SIBLING_ROWS_PER_TABLE);
        assert!(
            !batch.is_empty(),
            "expected real PG16 rows for sibling table '{}'",
            spec.name
        );
        let src_stats = pg_batch_to_stream_stats(spec, &batch);
        let max_id = insert_batch(&mut sess, spec, &batch).await;
        assert_eq!(Some(max_id), src_stats.max_id);
        sibling_rows_seeded += batch.len();
        src_stats_by_table.insert(spec.name.to_string(), src_stats);

        sess.execute_sql(spec.id_index_sql, Params::new())
            .await
            .unwrap_or_else(|e| panic!("sibling CREATE INDEX {} failed: {e}", spec.name));
        let expected_next = max_id + 1;
        let seq_name = format!("{}_id_seq", spec.name);
        recreate_sequence(&mut sess, &seq_name, expected_next, 1).await;
        sibling_seq_reports.push(SequenceReconciliation {
            sequence_name: seq_name,
            table: Some(spec.name.to_string()),
            column: Some("id".to_string()),
            expected_next,
            increment_by: 1,
            target_max_value: Some(max_id),
            migrated: true,
            collision_free: expected_next > max_id,
        });
    }
    if has_standalone_seq(cli.profile) {
        let last_val = pg_standalone_seq_last(psql);
        recreate_sequence(&mut sess, STANDALONE_SEQ_NAME, last_val + 5, 5).await;
        sibling_seq_reports.push(SequenceReconciliation {
            sequence_name: STANDALONE_SEQ_NAME.to_string(),
            table: None,
            column: None,
            expected_next: last_val + 5,
            increment_by: 5,
            target_max_value: None,
            migrated: true,
            collision_free: true,
        });
    }

    let mut pre_telemetry = Vec::new();
    let mut pre_tables = Vec::new();
    for spec in specs {
        let src_stats = &src_stats_by_table[spec.name];
        let tgt_stats = stream_varta_table_stats(&mut sess, spec, cli.read_chunk_size).await;
        let (tel, rec) = reconcile_table_parity(spec.name, src_stats, &tgt_stats, 1);
        pre_telemetry.push(tel);
        pre_tables.push(rec);
    }
    ensure_reconciliation_passed(&pre_telemetry)
        .expect("uncheckpointed sibling pre-cutover reconciliation must pass");
    let pre_recon = ReconciliationReport {
        passed: true,
        tables: pre_tables.clone(),
        sequences: sibling_seq_reports,
    };

    let sibling_ckpt = ScaleCheckpoint {
        version: 2,
        schema_fingerprint_sha256: schema_fingerprint(cli.profile),
        expected_total_rows: sibling_rows_seeded,
        ..ScaleCheckpoint::default()
    };
    atomic_write_json_fsync(&sibling_ckpt_path, &sibling_ckpt)
        .expect("write uncheckpointed sibling checkpoint");

    // Real encrypted VDBK v2 pre-cutover backup on the uncheckpointed full-schema sibling DB.
    let prepared = prepare_cutover_with_vdbk_backup(
        &sess,
        PitrCutoverConfig {
            cutover_id: &cutover_id,
            source_endpoint: "pg://synthetic-pg16.local/scale",
            target_endpoint: "vartadb://scale-target.local/pitr-unckpt-sibling",
            checkpoint_path: &sibling_ckpt_path,
            pre_cutover_backup_dir: &pre_bak_dir,
            manifest_path: &manifest_path,
            backup_key: &bak_key,
        },
        &pre_recon,
    )
    .await
    .expect("prepare_cutover_with_vdbk_backup (uncheckpointed sibling)");
    assert!(
        prepared.vdbk_v2_backup_verified,
        "VDBK v2 backup must be verified"
    );
    let pre_seq = prepared
        .pre_cutover_seq
        .expect("prepared pre_cutover_seq must be present");
    assert_eq!(prepared.rollback_target_commit_seq, Some(pre_seq));
    assert!(
        prepared.pre_cutover_wal_seq.is_some(),
        "prepared sibling pre_cutover_wal_seq must be present"
    );
    assert_eq!(
        prepared.pre_cutover_commit_seq_verified,
        Some(true),
        "prepared sibling pre_cutover_commit_seq_verified must be Some(true)"
    );
    assert!(
        prepared.pre_cutover_frames_copied.is_some(),
        "prepared sibling pre_cutover_frames_copied must be present"
    );
    assert_eq!(
        prepared.production_migration_authorization,
        PRODUCTION_MIGRATION_STATUS
    );
    assert_eq!(
        prepared.sessions_management_status,
        SESSIONS_MANAGEMENT_STATUS
    );

    let active = execute_cutover(&manifest_path).expect("execute_cutover (uncheckpointed PITR)");
    assert_eq!(active.state, CutoverState::CutoverActive);

    insert_post_cutover_pitr_rows(&mut sess, cli.profile).await;
    assert!(
        sess.metrics().latest_commit_seq > pre_seq,
        "post-cutover write must advance CommitSeq beyond pre_cutover_seq={pre_seq}"
    );

    let mut post_tables = Vec::new();
    let mut post_target_max_ids = BTreeMap::new();
    let mut all_post_matched = true;
    for spec in specs {
        let src_stats = &src_stats_by_table[spec.name];
        let tgt_stats = stream_varta_table_stats(&mut sess, spec, cli.read_chunk_size).await;
        post_target_max_ids.insert(spec.name.to_string(), tgt_stats.max_id);
        let (tel, rec) = reconcile_table_parity(spec.name, src_stats, &tgt_stats, 0);
        if !tel.matched {
            all_post_matched = false;
        }
        post_tables.push(rec);
    }
    assert!(
        !all_post_matched,
        "post-cutover target writes must diverge from untouched source before PITR rollback"
    );
    let post_sequences = build_fresh_post_sequences(psql, cli.profile, &post_target_max_ids);
    let post_recon = ReconciliationReport {
        passed: all_post_matched,
        tables: post_tables,
        sequences: post_sequences,
    };

    // Negative control A: wrong backup key fails closed without creating restore dir.
    let wrong_res = execute_rollback_with_pitr(
        &sess,
        PitrRollbackConfig {
            manifest_path: &manifest_path,
            target_db_dir: &sibling_db_dir,
            forensic_backup_dir: None,
            pitr_restore_dir: &neg_dir,
            pitr_restore_source: PitrRestoreSource::PreCutoverVdbkBackup,
            backup_key: &wrong_key,
            restore_key: &restore_key,
            reason: "w73 wrong key negative control",
        },
        &post_recon,
    )
    .await;
    let sibling_wrong_key_rejected = matches!(
        &wrong_res,
        Err(MigrateError::Cutover(msg)) if !msg.contains("expected 1, got")
    ) && !neg_dir.exists();
    assert!(
        sibling_wrong_key_rejected,
        "wrong backup key must fail closed on uncheckpointed sibling, got: {wrong_res:?}"
    );

    // Negative control B: future commit_seq fails closed with NotFound without creating restore dir.
    let pre_vdbk_dir = pre_bak_dir.join("vdbk_v2");
    let future_res = restore_pitr_to_commit_seq(
        &pre_vdbk_dir,
        &neg_dir,
        Some(&bak_key),
        Some(&restore_key),
        pre_seq.saturating_add(999),
        false,
    );
    let future_seq_rejected =
        matches!(future_res, Err(ref e) if e.code == ErrorCode::NotFound) && !neg_dir.exists();
    assert!(
        future_seq_rejected,
        "future commit_seq must fail closed with NotFound on uncheckpointed sibling, got: {future_res:?}"
    );

    // Negative control C: corrupt/tampered VDBK v2 manifest SHA-256 fails closed.
    let mut tampered_manifest: CutoverManifest =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read pitr manifest"))
            .expect("parse pitr manifest");
    tampered_manifest.vdbk_v2_manifest_sha256 = Some("f".repeat(64));
    atomic_write_json_fsync(&tampered_manifest_path, &tampered_manifest)
        .expect("write tampered manifest");
    let corrupt_res = execute_rollback_with_pitr(
        &sess,
        PitrRollbackConfig {
            manifest_path: &tampered_manifest_path,
            target_db_dir: &sibling_db_dir,
            forensic_backup_dir: None,
            pitr_restore_dir: &neg_dir,
            pitr_restore_source: PitrRestoreSource::PreCutoverVdbkBackup,
            backup_key: &bak_key,
            restore_key: &restore_key,
            reason: "w73 corrupt manifest sha negative control",
        },
        &post_recon,
    )
    .await;
    let _ = std::fs::remove_file(&tampered_manifest_path);
    let sibling_corrupt_manifest_rejected = matches!(
        &corrupt_res,
        Err(MigrateError::Cutover(msg)) if msg.contains("tampered")
    ) && !neg_dir.exists();
    assert!(
        sibling_corrupt_manifest_rejected,
        "tampered VDBK v2 manifest SHA-256 must fail closed, got: {corrupt_res:?}"
    );

    // Negative control C2: direct on-disk vdbk_v2/manifest.vdb tamper on a copied sibling backup dir.
    let sibling_tampered_vdbk_dir = cli.output_dir.join("pitr_tampered_vdbk");
    copy_vdbk_with_tampered_manifest(&pre_vdbk_dir, &sibling_tampered_vdbk_dir)
        .expect("copy sibling vdbk_v2 dir with tampered manifest.vdb");
    let sibling_vdb_tamper_res = restore_pitr_to_commit_seq(
        &sibling_tampered_vdbk_dir,
        &neg_dir,
        Some(&bak_key),
        Some(&restore_key),
        pre_seq,
        false,
    );
    let _ = std::fs::remove_dir_all(&sibling_tampered_vdbk_dir);
    let sibling_manifest_vdb_tamper_rejected = sibling_vdb_tamper_res.is_err() && !neg_dir.exists();
    assert!(
        sibling_manifest_vdb_tamper_rejected,
        "direct on-disk sibling vdbk_v2/manifest.vdb tamper must fail closed, got: {sibling_vdb_tamper_res:?}"
    );

    // Negative control D: source drift (tampered source_sha256) fails closed before rollback.
    let mut drifted_src = post_recon.clone();
    drifted_src.tables[0].source_sha256 = "0".repeat(64);
    let drift_res = execute_rollback_with_pitr(
        &sess,
        PitrRollbackConfig {
            manifest_path: &manifest_path,
            target_db_dir: &sibling_db_dir,
            forensic_backup_dir: None,
            pitr_restore_dir: &neg_dir,
            pitr_restore_source: PitrRestoreSource::PreCutoverVdbkBackup,
            backup_key: &bak_key,
            restore_key: &restore_key,
            reason: "w73 source drift negative control",
        },
        &drifted_src,
    )
    .await;
    let sibling_source_drift_rejected = matches!(
        &drift_res,
        Err(MigrateError::Cutover(msg)) if msg.contains("source database changed")
    ) && !neg_dir.exists();
    assert!(
        sibling_source_drift_rejected,
        "source drift must fail closed before rollback, got: {drift_res:?}"
    );

    // Positive forensic VDBK v2 backup + restore_pitr_to_commit_seq back to exact pre_cutover_seq.
    let rollback = execute_rollback_with_pitr(
        &sess,
        PitrRollbackConfig {
            manifest_path: &manifest_path,
            target_db_dir: &sibling_db_dir,
            forensic_backup_dir: Some(&forensic_dir),
            pitr_restore_dir: &restore_dir,
            pitr_restore_source: PitrRestoreSource::ForensicVdbkBackup,
            backup_key: &bak_key,
            restore_key: &restore_key,
            reason: "w73 trackc synthetic post-cutover PITR rollback verification",
        },
        &post_recon,
    )
    .await
    .expect("execute_rollback_with_pitr (uncheckpointed sibling)");
    assert_eq!(rollback.restored_commit_seq, pre_seq);
    assert_eq!(rollback.manifest.state, CutoverState::RolledBack);
    assert!(rollback.manifest.pitr_restore_verified);
    assert_eq!(rollback.manifest.pitr_restored_commit_seq, Some(pre_seq));
    assert_eq!(rollback.manifest.rollback_target_commit_seq, Some(pre_seq));
    let rollback_active_write_endpoint_matches_source = rollback.manifest.active_write_endpoint
        == rollback.manifest.source_endpoint
        && rollback.manifest.source_endpoint == "pg://synthetic-pg16.local/scale";
    assert!(
        rollback_active_write_endpoint_matches_source,
        "sibling rollback active_write_endpoint ({}) must match source_endpoint ({})",
        rollback.manifest.active_write_endpoint, rollback.manifest.source_endpoint
    );
    assert!(
        rollback.manifest.pre_cutover_wal_seq.is_some(),
        "sibling rollback manifest pre_cutover_wal_seq must be present"
    );
    assert_eq!(
        rollback.manifest.pre_cutover_commit_seq_verified,
        Some(true),
        "sibling rollback manifest pre_cutover_commit_seq_verified must be Some(true)"
    );
    assert!(
        rollback.manifest.pre_cutover_frames_copied.is_some(),
        "sibling rollback manifest pre_cutover_frames_copied must be present"
    );
    assert!(
        rollback.manifest.forensic_wal_seq.is_some(),
        "sibling rollback manifest forensic_wal_seq must be present"
    );
    assert_eq!(
        rollback.manifest.forensic_commit_seq_verified,
        Some(true),
        "sibling rollback manifest forensic_commit_seq_verified must be Some(true)"
    );
    assert!(
        rollback.manifest.forensic_frames_copied.is_some(),
        "sibling rollback manifest forensic_frames_copied must be present"
    );
    assert!(matches!(
        rollback.manifest.post_cutover_txns_preserved_or_isolated,
        Some(PostCutoverTxnDisposition::IsolatedToForensicVdbkBackup { .. })
    ));

    // Close sibling primary engine before reopening PITR-restored DB to preserve 1x peak RSS.
    let _ = sess.logout();
    sibling_adapter.engine().shutdown_and_wait().await;

    let rst_cfg =
        open_uncheckpointed_scale_adapter_with_key(&restore_dir, cli.max_frame_bytes, restore_key);
    let rst_adapter = ExperimentalEngineAdapter::open(rst_cfg, budgets)
        .await
        .expect("reopen PITR-restored encrypted sibling DB");
    let mut rst_sess = rst_adapter
        .open_session(
            Credentials {
                username: "migrator".to_string(),
                password: SecretString::new("scale-mig-pass".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("open session on PITR-restored sibling DB without re-bootstrap");
    assert_eq!(
        rst_sess.metrics().latest_commit_seq,
        pre_seq,
        "PITR-restored sibling DB latest_commit_seq must equal pre_cutover_seq"
    );

    let mut restored_telemetry = Vec::new();
    for (spec, pre_t) in specs.iter().zip(pre_tables.iter()) {
        assert_eq!(spec.name, pre_t.table);
        let src_stats = &src_stats_by_table[spec.name];
        let tgt_stats = stream_varta_table_stats(&mut rst_sess, spec, cli.read_chunk_size).await;
        let (tel, _) = reconcile_table_parity(spec.name, src_stats, &tgt_stats, 0);
        assert_eq!(
            tel.source_sha256, pre_t.source_sha256,
            "source SHA-256 drifted during sibling PITR verify on {}",
            spec.name
        );
        assert_eq!(
            tel.target_sha256, pre_t.target_sha256,
            "PITR-restored sibling target SHA-256 mismatch on {}",
            spec.name
        );
        restored_telemetry.push(tel);
    }
    let restored_reconciliation_passed = ensure_reconciliation_passed(&restored_telemetry).is_ok();
    assert!(
        restored_reconciliation_passed,
        "PITR-restored sibling reconciliation must match pre-cutover snapshot"
    );

    let room_absent = if has_pi3(cli.profile) {
        match rst_sess
            .execute_sql(
                "SELECT id FROM pi3_rooms WHERE room_code = 'ROOM-POST-CUTOVER-PITR';",
                Params::new(),
            )
            .await
            .expect("verify post-cutover PITR room absent")
        {
            AdapterQueryResult::Rows { rows, .. } => rows.is_empty(),
            other => panic!("unexpected result checking pi3_rooms post-cutover row: {other:?}"),
        }
    } else {
        true
    };
    let link_absent = if has_beebly(cli.profile) {
        match rst_sess
            .execute_sql(
                "SELECT id FROM beebly_links WHERE slug = 'syn-post-cutover-pitr';",
                Params::new(),
            )
            .await
            .expect("verify post-cutover PITR link absent")
        {
            AdapterQueryResult::Rows { rows, .. } => rows.is_empty(),
            other => panic!("unexpected result checking beebly_links post-cutover row: {other:?}"),
        }
    } else {
        true
    };
    let post_cutover_row_absent = room_absent && link_absent;
    assert!(
        post_cutover_row_absent,
        "post-cutover row must be absent after restore_pitr_to_commit_seq rollback"
    );

    let _ = rst_sess.logout();
    rst_adapter.engine().shutdown_and_wait().await;
    if !cli.keep_target {
        let _ = std::fs::remove_dir_all(&sibling_db_dir);
        let _ = std::fs::remove_dir_all(&pre_bak_dir);
        let _ = std::fs::remove_dir_all(&forensic_dir);
        let _ = std::fs::remove_dir_all(&restore_dir);
        let _ = std::fs::remove_dir_all(&neg_dir);
    }

    let wrong_key_rejected = post_ckpt.wrong_key_rejected && sibling_wrong_key_rejected;
    let corrupt_manifest_rejected =
        post_ckpt.corrupt_manifest_rejected && sibling_corrupt_manifest_rejected;
    let manifest_vdb_tamper_rejected =
        post_ckpt.manifest_vdb_tamper_rejected && sibling_manifest_vdb_tamper_rejected;
    let source_drift_rejected = post_ckpt.source_drift_rejected && sibling_source_drift_rejected;
    let uncheckpointed_pitr_drill_verified = rollback.manifest.vdbk_v2_backup_verified
        && rollback.restored_commit_seq == pre_seq
        && rollback_active_write_endpoint_matches_source
        && restored_reconciliation_passed
        && post_cutover_row_absent;
    let vdbk_v2_backup_verified = rollback.manifest.vdbk_v2_backup_verified;
    let pitr_restore_verified = post_ckpt.restore_verified && uncheckpointed_pitr_drill_verified;
    let passed = post_ckpt.restore_verified
        && post_ckpt.rollback_endpoint_matches_source
        && post_ckpt.zero_seq_rejected
        && post_ckpt.pre_ckpt_boundary_rejected != Some(false)
        && post_ckpt.future_seq_rejected
        && post_ckpt.manifest_vdb_tamper_rejected
        && post_ckpt.security_catalog_wrong_pw_rejected
        && post_ckpt.sequences_verified
        && post_ckpt.negative_constraints_passed
        && post_ckpt.duplicate_pk_idempotent_passed
        && post_ckpt.restored_reconciliation_passed
        && post_ckpt.post_cutover_row_absent
        && uncheckpointed_pitr_drill_verified
        && vdbk_v2_backup_verified
        && pitr_restore_verified
        && wrong_key_rejected
        && future_seq_rejected
        && corrupt_manifest_rejected
        && manifest_vdb_tamper_rejected
        && source_drift_rejected
        && rollback.manifest.pre_cutover_wal_seq.is_some()
        && rollback.manifest.pre_cutover_commit_seq_verified == Some(true)
        && rollback.manifest.pre_cutover_frames_copied.is_some()
        && rollback.manifest.forensic_wal_seq.is_some()
        && rollback.manifest.forensic_commit_seq_verified == Some(true)
        && rollback.manifest.forensic_frames_copied.is_some()
        && post_ckpt.pre_cutover_wal_seq.is_some()
        && post_ckpt.pre_cutover_commit_seq_verified == Some(true)
        && post_ckpt.pre_cutover_frames_copied.is_some()
        && post_ckpt.forensic_wal_seq.is_some()
        && post_ckpt.forensic_commit_seq_verified == Some(true)
        && post_ckpt.forensic_frames_copied.is_some();

    let report = PitrCutoverDrillReport {
        app_profile: cli.profile.as_str(),
        cutover_id,
        vdbk_v2_backup_verified,
        vdbk_v2_manifest_sha256: rollback.manifest.vdbk_v2_manifest_sha256,
        pitr_restore_verified,
        pitr_cutover_verified: passed,
        pre_cutover_seq: pre_seq,
        pre_cutover_wal_seq: rollback.manifest.pre_cutover_wal_seq,
        pre_cutover_commit_seq_verified: rollback.manifest.pre_cutover_commit_seq_verified,
        pre_cutover_frames_copied: rollback.manifest.pre_cutover_frames_copied,
        forensic_wal_seq: rollback.manifest.forensic_wal_seq,
        forensic_commit_seq_verified: rollback.manifest.forensic_commit_seq_verified,
        forensic_frames_copied: rollback.manifest.forensic_frames_copied,
        rollback_active_write_endpoint_matches_source,
        post_cutover_commit_seq: rollback.manifest.post_cutover_commit_seq,
        rollback_target_commit_seq: rollback.manifest.rollback_target_commit_seq,
        pitr_restored_commit_seq: rollback.restored_commit_seq,
        pitr_restore_source: "forensic_vdbk_backup",
        post_cutover_txn_disposition: rollback.manifest.post_cutover_txns_preserved_or_isolated,
        post_ckpt_pitr_restore_verified: post_ckpt.restore_verified,
        post_ckpt_pre_cutover_seq: post_ckpt.pre_cutover_seq,
        post_ckpt_checkpoint_commit_seq: post_ckpt.checkpoint_commit_seq,
        post_ckpt_pre_cutover_wal_seq: post_ckpt.pre_cutover_wal_seq,
        post_ckpt_pre_cutover_commit_seq_verified: post_ckpt.pre_cutover_commit_seq_verified,
        post_ckpt_pre_cutover_frames_copied: post_ckpt.pre_cutover_frames_copied,
        post_ckpt_forensic_wal_seq: post_ckpt.forensic_wal_seq,
        post_ckpt_forensic_commit_seq_verified: post_ckpt.forensic_commit_seq_verified,
        post_ckpt_forensic_frames_copied: post_ckpt.forensic_frames_copied,
        post_ckpt_rollback_endpoint_matches_source: post_ckpt.rollback_endpoint_matches_source,
        post_ckpt_restored_commit_seq: post_ckpt.restored_commit_seq,
        post_ckpt_restored_latest_commit_seq: post_ckpt.restored_latest_commit_seq,
        post_ckpt_vdbk_v2_manifest_sha256: post_ckpt.vdbk_v2_manifest_sha256,
        post_ckpt_zero_seq_rejected: post_ckpt.zero_seq_rejected,
        post_ckpt_pre_ckpt_boundary_rejected: post_ckpt.pre_ckpt_boundary_rejected,
        post_ckpt_future_seq_rejected: post_ckpt.future_seq_rejected,
        post_ckpt_manifest_vdb_tamper_rejected: post_ckpt.manifest_vdb_tamper_rejected,
        post_ckpt_security_catalog_wrong_pw_rejected: post_ckpt.security_catalog_wrong_pw_rejected,
        post_ckpt_sequences_verified: post_ckpt.sequences_verified,
        post_ckpt_negative_constraints_passed: post_ckpt.negative_constraints_passed,
        post_ckpt_duplicate_pk_idempotent_passed: post_ckpt.duplicate_pk_idempotent_passed,
        post_ckpt_restored_reconciliation_passed: post_ckpt.restored_reconciliation_passed,
        post_ckpt_row_absent: post_ckpt.post_cutover_row_absent,
        uncheckpointed_pitr_drill_verified,
        uncheckpointed_sibling_rows_seeded: sibling_rows_seeded,
        pitr_capability_boundary: PITR_CAPABILITY_BOUNDARY,
        wrong_key_rejected,
        future_seq_rejected: post_ckpt.future_seq_rejected && future_seq_rejected,
        corrupt_manifest_rejected,
        manifest_vdb_tamper_rejected,
        source_drift_rejected,
        restored_reconciliation_passed,
        post_cutover_row_absent,
        tables_verified: restored_telemetry.len(),
        production_migration_authorization: PRODUCTION_MIGRATION_STATUS,
        sessions_management_status: SESSIONS_MANAGEMENT_STATUS,
        elapsed_ms: post_ckpt.started_at.elapsed().as_millis(),
        passed,
    };
    let report_path = cli.output_dir.join("pitr_cutover_report.json");
    atomic_write_json_fsync(&report_path, &report).expect("write pitr_cutover_report.json");
    assert!(report.passed, "PITR cutover drill report failed");
    println!(
        "VDBK_PITR_CUTOVER_ROLLBACK_PASS profile={} pre_cutover_seq={} restored_seq={} \
         vdbk_v2_backup_verified={} pitr_restore_verified={} pitr_cutover_verified={} \
         post_ckpt_pitr_restore_verified={} post_ckpt_zero_seq_rejected={} \
         post_ckpt_pre_ckpt_boundary_rejected={:?} post_ckpt_future_seq_rejected={} \
         uncheckpointed_pitr_drill_verified={} uncheckpointed_sibling_rows={} \
         wrong_key_rejected={} future_seq_rejected={} corrupt_manifest_rejected={} \
         manifest_vdb_tamper_rejected={} source_drift_rejected={} restored_reconciled={} \
         post_cutover_row_absent={} tables_verified={}",
        report.app_profile,
        report.pre_cutover_seq,
        report.pitr_restored_commit_seq,
        report.vdbk_v2_backup_verified,
        report.pitr_restore_verified,
        report.pitr_cutover_verified,
        report.post_ckpt_pitr_restore_verified,
        report.post_ckpt_zero_seq_rejected,
        report.post_ckpt_pre_ckpt_boundary_rejected,
        report.post_ckpt_future_seq_rejected,
        report.uncheckpointed_pitr_drill_verified,
        report.uncheckpointed_sibling_rows_seeded,
        report.wrong_key_rejected,
        report.future_seq_rejected,
        report.corrupt_manifest_rejected,
        report.manifest_vdb_tamper_rejected,
        report.source_drift_rejected,
        report.restored_reconciliation_passed,
        report.post_cutover_row_absent,
        report.tables_verified
    );
    report
}

fn load_or_new_checkpoint(path: &Path) -> (ScaleCheckpoint, bool) {
    if path.exists() {
        let bytes = std::fs::read(path).expect("read checkpoint");
        let ckpt: ScaleCheckpoint = serde_json::from_slice(&bytes).expect("parse checkpoint");
        (ckpt, true)
    } else {
        (
            ScaleCheckpoint {
                version: 2,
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
        if sb != cb {
            return Err(format!(
                "source bounds changed on '{tbl}': saved={sb:?}, current={cb:?}"
            ));
        }
    }
    Ok(())
}

fn check_snapshot_and_source_parity(
    ckpt: &ScaleCheckpoint,
    profile: AppProfile,
    current_snap_id: &str,
    current_bounds: &BTreeMap<String, TableSnapshotBounds>,
    psql: &mut PsqlSession,
    chunk_size: usize,
    strict_snapshot_check: bool,
) -> Result<(Option<bool>, Option<bool>), String> {
    let enforce_snap_id = strict_snapshot_check || ckpt.pg_snapshot_id.is_some();
    let enforce_digests = strict_snapshot_check || !ckpt.source_digests.is_empty();
    let mut errors = Vec::new();

    if enforce_snap_id && ckpt.pg_snapshot_id.as_deref() != Some(current_snap_id) {
        errors.push(format!(
            "snapshot_mismatch saved={:?} current={current_snap_id}",
            ckpt.pg_snapshot_id
        ));
    }

    if let Err(msg) = check_snapshot_bounds_match(&ckpt.source_bounds, current_bounds) {
        errors.push(format!("bounds_mismatch {msg}"));
    }

    if enforce_digests {
        let current_digests = stream_all_pg_digests(psql, profile, chunk_size);
        for spec in active_table_specs(profile) {
            match (
                ckpt.source_digests.get(spec.name),
                current_digests.get(spec.name),
            ) {
                (Some(saved), Some(cur)) if saved == cur => {}
                (saved, cur) => errors.push(format!(
                    "source_digest_mismatch table={} saved={saved:?} current={cur:?}",
                    spec.name
                )),
            }
        }
    }

    if errors.is_empty() {
        Ok((
            enforce_snap_id.then_some(true),
            enforce_digests.then_some(true),
        ))
    } else {
        Err(errors.join("; "))
    }
}

#[tokio::main]
async fn main() {
    run_digest_self_checks();
    let cli = parse_args();
    std::fs::create_dir_all(&cli.output_dir).expect("create output dir");
    let conninfo = std::env::var("PG_CONNINFO").unwrap_or_default();

    match cli.mode {
        RunMode::Seed => {
            seed_synthetic_pg16(&conninfo, cli.profile, cli.rows);
            return;
        }
        RunMode::VerifyMutationDetection => {
            verify_mutation_detection(&conninfo, cli.profile, cli.rows);
            return;
        }
        RunMode::VerifyExistingRowMutation => {
            verify_existing_row_mutation(&cli, &conninfo);
            return;
        }
        RunMode::VerifyEqualRowcountMutation => {
            verify_equal_rowcount_mutation(&cli, &conninfo);
            return;
        }
        RunMode::VerifySnapshotSemantics => {
            verify_snapshot_semantics(&cli, &conninfo);
            return;
        }
        RunMode::VerifySqlSemantics => {
            verify_sql_semantics(&cli, &conninfo).await;
            return;
        }
        RunMode::Migrate => {}
    }

    let max_frame_bytes_is_default = cli.max_frame_bytes == DEFAULT_MAX_FRAME_BYTES;
    println!(
        "CONFIG rows={} batch_size={} read_chunk_size={} max_frame_bytes={} \
         is_default={} strict_snapshot_check={} corrupted_target_probe={}",
        cli.rows,
        cli.batch_size,
        cli.read_chunk_size,
        cli.max_frame_bytes,
        max_frame_bytes_is_default,
        cli.strict_snapshot_check,
        cli.verify_corrupted_target_probe
    );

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
    let specs = active_table_specs(cli.profile);
    let current_bounds = capture_all_bounds(&mut psql, cli.profile);
    let actual_total_rows: usize = current_bounds.values().map(|b| b.row_count).sum();
    let fp = schema_fingerprint(cli.profile);
    let pi3_fp = schema_fingerprint_for_specs(PI3_FULL_SPECS, false);
    let beebly_fp = schema_fingerprint_for_specs(BEEBLY_FULL_SPECS, true);

    let (mut ckpt, resumed_from_checkpoint) = load_or_new_checkpoint(&cli.checkpoint);
    let mut resumed_from_table: Option<String> = None;
    let mut resumed_from_last_id: Option<i64> = None;
    let mut snapshot_id_matched_on_resume: Option<bool> = None;
    let mut source_digests_matched_on_resume: Option<bool> = None;
    if resumed_from_checkpoint {
        assert_eq!(
            ckpt.schema_fingerprint_sha256, fp,
            "checkpoint schema fingerprint mismatch"
        );
        match check_snapshot_and_source_parity(
            &ckpt,
            cli.profile,
            &snap_id,
            &current_bounds,
            &mut psql,
            cli.read_chunk_size,
            cli.strict_snapshot_check,
        ) {
            Ok((snap_ok, digest_ok)) => {
                snapshot_id_matched_on_resume = snap_ok;
                source_digests_matched_on_resume = digest_ok;
            }
            Err(msg) => {
                eprintln!("SOURCE_MUTATION_DETECTED: {msg}");
                let _ = std::io::stderr().flush();
                std::process::exit(EXIT_SOURCE_MUTATION);
            }
        }
        for spec in specs {
            if let Some(p) = ckpt.tables.get(spec.name) {
                if !p.completed && p.last_id > 0 {
                    resumed_from_table = Some(spec.name.to_string());
                    resumed_from_last_id = Some(p.last_id);
                    break;
                }
            }
        }
    } else {
        ckpt.version = 2;
        ckpt.schema_fingerprint_sha256 = fp.clone();
        ckpt.expected_total_rows = actual_total_rows;
        ckpt.pg_snapshot_id = Some(snap_id.clone());
        ckpt.source_bounds = current_bounds.clone();
        if cli.strict_snapshot_check {
            ckpt.source_digests =
                stream_all_pg_digests(&mut psql, cli.profile, cli.read_chunk_size);
        }
        atomic_write_json_fsync(&cli.checkpoint, &ckpt).expect("save initial checkpoint");
    }

    let engine_cfg = open_scale_adapter(&cli.target_dir, cli.max_frame_bytes);
    let budgets = AdapterBudgets {
        max_rows: 100_000,
        query_timeout: Duration::from_secs(120),
        ..AdapterBudgets::default()
    };
    let adapter = ExperimentalEngineAdapter::open(engine_cfg, budgets)
        .await
        .expect("open encrypted varta-core");
    let pass = SecretString::new("scale-mig-pass".to_string());
    match adapter.bootstrap_owner("migrator", &pass) {
        Ok(_) => {}
        Err(e) if resumed_from_checkpoint && e.error_code() == ErrorCode::AlreadyExists => {}
        Err(e) => panic!("bootstrap owner failed: {e}"),
    }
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

    ensure_schema(&mut session, cli.profile).await;

    // 1. Batched keyset migration inside repeatable-read snapshot.
    let t_mig = Instant::now();
    let mut rows_migrated_this_run = 0usize;
    for spec in specs {
        let mut prog = ckpt.tables.get(spec.name).cloned().unwrap_or_default();
        if prog.completed {
            continue;
        }
        let t_table = Instant::now();
        let mut table_rows_this_run = 0usize;
        let table_target_rows = current_bounds[spec.name].row_count;
        loop {
            if let Some((ftbl, fidx)) = cli.fail_on_batch.as_ref() {
                if ftbl == spec.name && *fidx == prog.batches_done {
                    ckpt.prior_load_elapsed_ms = ckpt
                        .prior_load_elapsed_ms
                        .saturating_add(t_mig.elapsed().as_millis());
                    ckpt.prior_rows_migrated = ckpt
                        .prior_rows_migrated
                        .saturating_add(rows_migrated_this_run);
                    atomic_write_json_fsync(&cli.checkpoint, &ckpt)
                        .expect("save checkpoint elapsed time before simulated fault");
                    let _ckpt_seq = adapter
                        .engine()
                        .checkpoint()
                        .await
                        .expect("checkpoint before simulated fault");
                    let _ = verify_chunked_checkpoints(&cli.target_dir, cli.max_frame_bytes);
                    let _ = session.logout();
                    adapter.engine().shutdown_and_wait().await;
                    drop(psql);
                    eprintln!(
                        "SimulatedFault table={} batch_index={} last_id={} prior_load_ms={} prior_rows={} max_frame_bytes={}",
                        spec.name,
                        prog.batches_done,
                        prog.last_id,
                        ckpt.prior_load_elapsed_ms,
                        ckpt.prior_rows_migrated,
                        cli.max_frame_bytes
                    );
                    let _ = std::io::stderr().flush();
                    std::process::exit(EXIT_SIMULATED_FAULT);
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
            table_rows_this_run += batch_len;
            rows_migrated_this_run += batch_len;
            ckpt.tables.insert(spec.name.to_string(), prog.clone());
            atomic_write_json_fsync(&cli.checkpoint, &ckpt).expect("save batch checkpoint");
            if prog.batches_done == 1 || prog.batches_done.is_multiple_of(10) {
                let elapsed_s = t_table.elapsed().as_secs_f64().max(0.001);
                println!(
                    "PROGRESS table={} rows_committed={}/{} batches={} last_id={} \
                     elapsed_s={elapsed_s:.2} rows_per_s={:.1} rss_kib={:?}",
                    spec.name,
                    prog.rows_committed,
                    table_target_rows,
                    prog.batches_done,
                    prog.last_id,
                    (table_rows_this_run as f64) / elapsed_s,
                    read_proc_status_kib("VmRSS:")
                );
                let _ = std::io::stdout().flush();
            }
        }
        let elapsed_s = t_table.elapsed().as_secs_f64().max(0.001);
        println!(
            "TABLE_LOADED table={} rows_committed={} batches={} elapsed_s={elapsed_s:.2} \
             rows_per_s={:.1} rss_kib={:?}",
            spec.name,
            prog.rows_committed,
            prog.batches_done,
            (table_rows_this_run as f64) / elapsed_s,
            read_proc_status_kib("VmRSS:")
        );
        let _ = std::io::stdout().flush();
    }
    let migrate_ms = t_mig.elapsed().as_millis();

    // 2. Post-load unique `id` indexes & sequence reconciliation.
    let t_idx_seq = Instant::now();
    let mut seq_reports = Vec::new();
    for spec in specs {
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
    if has_standalone_seq(cli.profile) {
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
    }
    atomic_write_json_fsync(&cli.checkpoint, &ckpt).expect("save post-load checkpoint");
    let ckpt_seq = adapter
        .engine()
        .checkpoint()
        .await
        .expect("explicit chunked live checkpoint");
    let ckpt_stats = verify_chunked_checkpoints(&cli.target_dir, cli.max_frame_bytes);
    println!(
        "CHUNKED_CHECKPOINT_PASS seq={ckpt_seq} max_frame_bytes={} is_default={} \
         chunk_files={} index_files={} max_file_bytes={} total_ckpt_bytes={}",
        cli.max_frame_bytes,
        max_frame_bytes_is_default,
        ckpt_stats.chunk_files,
        ckpt_stats.index_files,
        ckpt_stats.max_file_bytes,
        ckpt_stats.total_bytes
    );
    let index_seq_ms = t_idx_seq.elapsed().as_millis();

    // 3. Streaming O(1)-memory multiset SHA-256 reconciliation (source PG16 vs target VartaDB).
    let t_rec = Instant::now();
    let mut table_telemetry = Vec::new();
    let mut recon_tables = Vec::new();
    let (probe_table_name, _) = cli.profile.default_corrupted_probe_target();
    let mut src_probe_stats: Option<StreamStats> = None;
    for spec in specs {
        let src_stats = stream_pg_table_stats(&mut psql, spec, cli.read_chunk_size);
        let tgt_stats = stream_varta_table_stats(&mut session, spec, cli.read_chunk_size).await;
        if spec.name == probe_table_name && cli.verify_corrupted_target_probe {
            src_probe_stats = Some(src_stats.clone());
        }
        let batches_migrated = ckpt.tables.get(spec.name).map_or(0, |p| p.batches_done);
        let (tel, rec) =
            reconcile_table_parity(spec.name, &src_stats, &tgt_stats, batches_migrated);
        println!(
            "RECONCILED table={} src_rows={} tgt_rows={} src_sha256={} tgt_sha256={} \
             nulls={}/{} empties={}/{} matched={}",
            tel.table,
            tel.source_rows,
            tel.target_rows,
            tel.source_sha256,
            tel.target_sha256,
            tel.source_null_text_cells,
            tel.target_null_text_cells,
            tel.source_empty_text_cells,
            tel.target_empty_text_cells,
            tel.matched
        );
        table_telemetry.push(tel);
        recon_tables.push(rec);
    }
    let reconcile_ms = t_rec.elapsed().as_millis();
    if let Err(msg) = ensure_reconciliation_passed(&table_telemetry) {
        eprintln!("RECONCILIATION_MISMATCH: {msg}");
        let _ = session.logout();
        adapter.engine().shutdown_and_wait().await;
        drop(psql);
        std::process::exit(EXIT_RECONCILE_MISMATCH);
    }
    let all_matched = true;

    // 3b. Optional corrupted-target negative probe (mutates 1 target cell, asserts fail-closed, restores).
    let corrupted_target_probe_verified = if cli.verify_corrupted_target_probe {
        let src_probe =
            src_probe_stats.unwrap_or_else(|| panic!("saved {probe_table_name} source stats"));
        Some(
            run_corrupted_target_probe(&mut session, cli.profile, &src_probe, cli.read_chunk_size)
                .await,
        )
    } else {
        None
    };

    // 4. Negative constraint probes + standalone sequence nextval check.
    let t_con = Instant::now();
    run_negative_constraint_probes(&mut session, cli.profile).await;
    if has_standalone_seq(cli.profile) {
        verify_standalone_sequence(&mut session).await;
    }
    let constraints_ms = t_con.elapsed().as_millis();

    // 5. Optional cutover + rollback drill (runs on 100k / 1M final verification).
    let recon_report = ReconciliationReport {
        passed: all_matched,
        tables: recon_tables,
        sequences: seq_reports.clone(),
    };
    let t_cut = Instant::now();
    let (
        cutover_rollback_verified,
        cutover_final_state,
        pre_cutover_backup_verified,
        post_rollback_reconciliation_passed,
        post_rollback_sequences_verified,
        post_rollback_sequence_checks,
    ) = if cli.run_cutover_drill {
        let (ok, st, bak_ok, post_ok, seq_checks) = run_cutover_and_rollback_drill(
            &cli,
            &mut psql,
            &mut session,
            &current_bounds,
            &recon_report,
        )
        .await;
        (
            Some(ok),
            Some(st),
            Some(bak_ok),
            Some(post_ok),
            Some(seq_checks.iter().all(|c| c.matched)),
            seq_checks,
        )
    } else {
        (None, None, None, None, None, Vec::new())
    };
    let cutover_rollback_ms = t_cut.elapsed().as_millis();
    let peak_rss_kib = read_proc_status_kib("VmHWM:");
    let final_rss_kib = read_proc_status_kib("VmRSS:");
    let target_disk_bytes = dir_bytes(&cli.target_dir);

    let post_ckpt_pending = if cli.run_pitr_cutover_drill {
        // Persist any trailing non-DML sequence resets (e.g. `beebly_links_id_seq` restored
        // by `recreate_sequence` after the last rollback DELETE) into a fresh checkpoint so
        // the post-checkpoint VDBK v2 backup's logical `to_commit_seq` PITR boundary includes them.
        adapter
            .engine()
            .checkpoint()
            .await
            .expect("checkpoint reconciled sequence state before post-ckpt PITR drill");
        Some(run_pitr_post_ckpt_restore_check(&cli, &mut psql, &mut session, &recon_report).await)
    } else {
        None
    };

    let _ = session.logout();
    adapter.engine().shutdown_and_wait().await;

    let (
        vdbk_v2_backup_verified,
        pitr_restore_verified,
        pitr_cutover_verified,
        pitr_pre_cutover_seq,
        pitr_restored_commit_seq,
    ) = if let Some(pending) = post_ckpt_pending {
        let post_ckpt = verify_post_ckpt_pitr_restored_db(
            &cli,
            &mut psql,
            &current_bounds,
            &recon_report,
            pending,
        )
        .await;
        let pitr_report = run_uncheckpointed_pitr_cutover_drill(&cli, &mut psql, post_ckpt).await;
        (
            Some(pitr_report.vdbk_v2_backup_verified),
            Some(pitr_report.pitr_restore_verified),
            Some(pitr_report.pitr_cutover_verified),
            Some(pitr_report.pre_cutover_seq),
            Some(pitr_report.pitr_restored_commit_seq),
        )
    } else {
        (None, None, None, None, None)
    };

    let total_ms = t_total.elapsed().as_millis();
    let resumed_migration_ms = migrate_ms;
    let resumed_migration_rows = rows_migrated_this_run;
    let resumed_migration_rows_per_sec =
        (resumed_migration_rows as f64) / ((resumed_migration_ms.max(1) as f64) / 1000.0);
    let full_dataset_end_to_end_load_ms = ckpt.prior_load_elapsed_ms.saturating_add(migrate_ms);
    let full_dataset_end_to_end_load_rows = ckpt
        .prior_rows_migrated
        .saturating_add(rows_migrated_this_run);
    let full_dataset_end_to_end_load_rows_per_sec = (full_dataset_end_to_end_load_rows as f64)
        / ((full_dataset_end_to_end_load_ms.max(1) as f64) / 1000.0);
    let reconciliation_ms = reconcile_ms;
    let reconciliation_rows_per_sec =
        ((actual_total_rows * 2) as f64) / ((reconciliation_ms.max(1) as f64) / 1000.0);

    println!(
        "THROUGHPUT_SUMMARY full_dataset_rows={full_dataset_end_to_end_load_rows} \
         full_dataset_end_to_end_load_ms={full_dataset_end_to_end_load_ms} \
         full_dataset_end_to_end_load_rows_per_sec={full_dataset_end_to_end_load_rows_per_sec:.2} \
         resumed_rows={resumed_migration_rows} \
         resumed_migration_ms={resumed_migration_ms} \
         resumed_migration_rows_per_sec={resumed_migration_rows_per_sec:.2} \
         reconciliation_ms={reconciliation_ms} \
         reconciliation_rows_per_sec={reconciliation_rows_per_sec:.2}"
    );

    let report = ScaleTelemetryReport {
        schema_suite: cli.profile.schema_suite_name(),
        app_profile: cli.profile.as_str(),
        pi3_schema_fingerprint_sha256: pi3_fp,
        beebly_schema_fingerprint_sha256: beebly_fp,
        production_migration_authorization: PRODUCTION_MIGRATION_STATUS,
        sessions_management_status: SESSIONS_MANAGEMENT_STATUS,
        requested_rows: cli.rows,
        actual_total_rows,
        batch_size: cli.batch_size,
        read_chunk_size: cli.read_chunk_size,
        max_frame_bytes: cli.max_frame_bytes,
        max_frame_bytes_is_default,
        chunked_live_checkpoint_verified: true,
        checkpoint_chunk_files: ckpt_stats.chunk_files,
        checkpoint_index_files: ckpt_stats.index_files,
        max_checkpoint_file_bytes: ckpt_stats.max_file_bytes,
        resumed_from_checkpoint,
        resumed_from_table,
        resumed_from_last_id,
        strict_snapshot_check: cli.strict_snapshot_check,
        snapshot_id_matched_on_resume,
        source_digests_matched_on_resume,
        snapshot_isolation_level: iso,
        pg_snapshot_id: snap_id,
        schema_fingerprint_sha256: fp,
        migrate_ms,
        prior_load_elapsed_ms: ckpt.prior_load_elapsed_ms,
        prior_rows_migrated: ckpt.prior_rows_migrated,
        full_dataset_end_to_end_load_ms,
        full_dataset_end_to_end_load_rows,
        full_dataset_end_to_end_load_rows_per_sec,
        resumed_migration_ms,
        resumed_migration_rows,
        resumed_migration_rows_per_sec,
        index_seq_ms,
        reconcile_ms,
        reconciliation_ms,
        constraints_ms,
        cutover_rollback_ms,
        total_ms,
        reconciliation_rows_per_sec,
        peak_rss_kib,
        final_rss_kib,
        target_disk_bytes,
        constraints_negative_checks_passed: true,
        corrupted_target_probe_verified,
        sequences_verified: seq_reports,
        cutover_rollback_verified,
        pre_cutover_backup_verified,
        post_rollback_reconciliation_passed,
        post_rollback_sequences_verified,
        post_rollback_sequence_checks,
        cutover_final_state,
        vdbk_v2_backup_verified,
        pitr_restore_verified,
        pitr_cutover_verified,
        pitr_pre_cutover_seq,
        pitr_restored_commit_seq,
        tables: table_telemetry,
        passed: all_matched,
    };
    let report_path = cli.output_dir.join("scale_report.json");
    atomic_write_json_fsync(&report_path, &report).expect("write scale_report.json");
    println!(
        "VARTAMIGRATE_SCALE_PASS {}",
        serde_json::to_string(&report).expect("serialize scale report")
    );

    drop(psql);
    if !cli.keep_target {
        let _ = std::fs::remove_dir_all(&cli.target_dir);
    }
}

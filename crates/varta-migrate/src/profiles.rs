//! Separate complete synthetic application profiles for `PI3` and `beeb.ly` (`OD-P3-W72-ADDENDUM-001` §4).
//!
//! 100% synthetic/anonymized schemas and generated datasets only. Zero access to proprietary
//! repositories, credentials, exports, or production data.
//! `Production migration = NOT_AUTHORIZED`, `sessions_management = UNSUPPORTED`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use varta_security::sha256_hex;

use crate::pipeline::{table_sha256, SyntheticPgSource};
use crate::report::{PRODUCTION_MIGRATION_STATUS, SESSIONS_MANAGEMENT_STATUS};
use crate::schema::{
    assess_compatibility, schema_fingerprint_sha256, topological_table_order, CellValue,
    CompatibilityReport, LogicalRow, MigrateError, PgCheckConstraint, PgColumn, PgFkAction,
    PgForeignKey, PgIdentitySpec, PgIndex, PgSequence, PgTable, PgTableMetadata,
    PgUniqueConstraint, SourceCatalogReader,
};

/// Canonical table names for the full synthetic `PI3` application profile.
pub const PI3_PROFILE_TABLES: &[&str] = &[
    "syn_sites",
    "syn_displays",
    "syn_schedules",
    "pi3_rooms",
    "pi3_bookings",
];

/// Canonical table names for the full synthetic `beeb.ly` application profile.
pub const BEEBLY_PROFILE_TABLES: &[&str] = &[
    "syn_workspaces",
    "syn_memberships",
    "beebly_links",
    "beebly_clicks",
];

/// Standalone sequences for the full synthetic `beeb.ly` application profile.
pub const BEEBLY_STANDALONE_SEQUENCES: &[&str] = &["beebly_audit_seq"];

/// Complete synthetic application profile selector (`--profile pi3|beebly|combined`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppProfile {
    Pi3,
    Beebly,
    Combined,
}

impl AppProfile {
    pub fn parse(raw: &str) -> Result<Self, MigrateError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pi3" => Ok(Self::Pi3),
            "beebly" | "beeb.ly" => Ok(Self::Beebly),
            "combined" => Ok(Self::Combined),
            other => Err(MigrateError::Incompatible(format!(
                "unknown --profile '{other}'; expected one of: pi3, beebly, combined"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pi3 => "pi3",
            Self::Beebly => "beebly",
            Self::Combined => "combined",
        }
    }

    pub fn schema_suite_name(self) -> &'static str {
        match self {
            Self::Pi3 => "synthetic_pi3_full",
            Self::Beebly => "synthetic_beebly_full",
            Self::Combined => "synthetic_pi3_and_beebly_full",
        }
    }

    pub fn table_names(self) -> Vec<&'static str> {
        match self {
            Self::Pi3 => PI3_PROFILE_TABLES.to_vec(),
            Self::Beebly => BEEBLY_PROFILE_TABLES.to_vec(),
            Self::Combined => {
                let mut all =
                    Vec::with_capacity(PI3_PROFILE_TABLES.len() + BEEBLY_PROFILE_TABLES.len());
                all.extend_from_slice(PI3_PROFILE_TABLES);
                all.extend_from_slice(BEEBLY_PROFILE_TABLES);
                all
            }
        }
    }

    pub fn standalone_sequences(self) -> &'static [&'static str] {
        match self {
            Self::Pi3 => &[],
            Self::Beebly | Self::Combined => BEEBLY_STANDALONE_SEQUENCES,
        }
    }

    pub fn default_interrupt_table(self) -> &'static str {
        match self {
            Self::Pi3 => "pi3_bookings",
            Self::Beebly | Self::Combined => "beebly_clicks",
        }
    }

    pub fn default_equal_rowcount_target(self) -> (&'static str, &'static str) {
        match self {
            Self::Pi3 => ("pi3_bookings", "attendees"),
            Self::Beebly | Self::Combined => ("beebly_clicks", "latency_ms"),
        }
    }

    pub fn default_corrupted_probe_target(self) -> (&'static str, &'static str) {
        match self {
            Self::Pi3 | Self::Combined => ("pi3_rooms", "capacity"),
            Self::Beebly => ("beebly_links", "click_limit"),
        }
    }

    pub fn min_synthetic_rows(self) -> usize {
        match self {
            Self::Pi3 => 10,
            Self::Beebly => 8,
            Self::Combined => 20,
        }
    }
}

/// Per-application schema compatibility assessment and deterministic DDL fingerprint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileAssessment {
    pub profile: AppProfile,
    pub schema_suite: String,
    pub schema_fingerprint_sha256: String,
    pub table_order: Vec<String>,
    pub standalone_sequences: Vec<String>,
    pub compatibility: CompatibilityReport,
    pub governance_flags: BTreeMap<String, String>,
}

/// Separate deterministic DDL fingerprints for `pi3`, `beebly`, and `combined` full profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileFingerprintPair {
    pub pi3_schema_fingerprint_sha256: String,
    pub beebly_schema_fingerprint_sha256: String,
    pub combined_schema_fingerprint_sha256: String,
    pub production_migration_authorization: String,
    pub sessions_management_status: String,
}

/// Per-table source snapshot digest used for generalized drift rejection across any app table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSourceDigestSnapshot {
    pub row_count: usize,
    pub sha256: String,
}

fn identity_id_spec(seq_name: &str, last_value: usize) -> PgIdentitySpec {
    PgIdentitySpec {
        column: "id".to_string(),
        sequence_name: seq_name.to_string(),
        always: false,
        increment_by: 1,
        start_value: Some(1),
        min_value: Some(1),
        max_value: Some(i64::MAX),
        cycle: false,
        last_value: Some(last_value as i64),
        is_called: last_value > 0,
    }
}

fn col(name: &str, pg_type: &str, nullable: bool, is_primary_key: bool) -> PgColumn {
    PgColumn {
        name: name.to_string(),
        pg_type: pg_type.to_string(),
        nullable,
        is_primary_key,
    }
}

fn row_of<const N: usize>(pairs: [(&str, CellValue); N]) -> LogicalRow {
    let mut m = BTreeMap::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    m
}

fn add_pi3_tables(src: &mut SyntheticPgSource, total_rows: usize) -> Result<(), MigrateError> {
    if total_rows < AppProfile::Pi3.min_synthetic_rows() {
        return Err(MigrateError::Incompatible(format!(
            "PI3 synthetic profile requires at least {} rows, got {total_rows}",
            AppProfile::Pi3.min_synthetic_rows()
        )));
    }

    let sites_n = (total_rows / 20).clamp(2, 50);
    let displays_n = (total_rows / 10).clamp(2, 200);
    let schedules_n = (total_rows / 10).clamp(2, 500);
    let rooms_n = (total_rows / 50).clamp(2, 1_000);
    let bookings_n = total_rows - sites_n - displays_n - schedules_n - rooms_n;

    // 1. syn_sites (self-referential parent_id FK with CHECK (parent_id <> id))
    let sites_tbl = PgTable {
        schema: "public".to_string(),
        name: "syn_sites".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("site_code", "text", false, false),
            col("site_name", "text", false, false),
            col("timezone", "text", false, false),
            col("parent_id", "bigint", true, false),
            col("is_active", "boolean", false, false),
            col("created_at", "timestamptz", false, false),
        ],
    };
    let sites_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_syn_sites_site_code".to_string(),
            columns: vec!["site_code".to_string()],
        }],
        foreign_keys: vec![PgForeignKey {
            name: "fk_syn_sites_parent".to_string(),
            columns: vec!["parent_id".to_string()],
            referenced_table: "syn_sites".to_string(),
            referenced_columns: vec!["id".to_string()],
            on_delete: PgFkAction::NoAction,
            on_update: PgFkAction::NoAction,
            deferrable: false,
        }],
        check_constraints: vec![PgCheckConstraint {
            name: "ck_syn_sites_no_self_parent".to_string(),
            expression: "(parent_id <> id)".to_string(),
        }],
        identities: vec![identity_id_spec("syn_sites_id_seq", sites_n)],
        ..PgTableMetadata::default()
    };
    let sites_rows: Vec<LogicalRow> = (1..=sites_n)
        .map(|i| {
            let parent = if i == 1 {
                CellValue::Null
            } else {
                CellValue::Int(1)
            };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("site_code", CellValue::Text(format!("SITE-{i:04}"))),
                ("site_name", CellValue::Text(format!("Synthetic Site {i}"))),
                ("timezone", CellValue::Text("UTC".to_string())),
                ("parent_id", parent),
                ("is_active", CellValue::Bool(true)),
                (
                    "created_at",
                    CellValue::Timestamp(format!(
                        "2026-01-01T00:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(sites_tbl, sites_meta, sites_rows);

    // 2. syn_displays (FK -> syn_sites(id), NULL vs "" heartbeat label)
    let displays_tbl = PgTable {
        schema: "public".to_string(),
        name: "syn_displays".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("site_id", "bigint", false, false),
            col("display_code", "text", false, false),
            col("resolution", "text", false, false),
            col("is_online", "boolean", false, false),
            col("last_heartbeat_label", "text", true, false),
            col("last_seen_at", "timestamptz", false, false),
        ],
    };
    let displays_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_syn_displays_display_code".to_string(),
            columns: vec!["display_code".to_string()],
        }],
        foreign_keys: vec![PgForeignKey {
            name: "fk_syn_displays_site".to_string(),
            columns: vec!["site_id".to_string()],
            referenced_table: "syn_sites".to_string(),
            referenced_columns: vec!["id".to_string()],
            on_delete: PgFkAction::NoAction,
            on_update: PgFkAction::NoAction,
            deferrable: false,
        }],
        indexes: vec![PgIndex {
            name: "idx_syn_displays_site_id".to_string(),
            columns: vec!["site_id".to_string()],
            unique: false,
            method: "btree".to_string(),
            where_clause: None,
            is_expression: false,
        }],
        identities: vec![identity_id_spec("syn_displays_id_seq", displays_n)],
        ..PgTableMetadata::default()
    };
    let displays_rows: Vec<LogicalRow> = (1..=displays_n)
        .map(|i| {
            let hb = match i % 3 {
                0 => CellValue::Null,
                1 => CellValue::Text(String::new()),
                _ => CellValue::Text(format!("hb-{i}")),
            };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("site_id", CellValue::Int((((i - 1) % sites_n) + 1) as i64)),
                ("display_code", CellValue::Text(format!("DISP-{i:05}"))),
                (
                    "resolution",
                    CellValue::Text(if i % 2 == 0 { "3840x2160" } else { "1920x1080" }.to_string()),
                ),
                ("is_online", CellValue::Bool(i % 4 != 0)),
                ("last_heartbeat_label", hb),
                (
                    "last_seen_at",
                    CellValue::Timestamp(format!(
                        "2026-01-10T00:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(displays_tbl, displays_meta, displays_rows);

    // 3. syn_schedules (composite UNIQUE (site_id, slot_code), nullable FK display_id)
    let schedules_tbl = PgTable {
        schema: "public".to_string(),
        name: "syn_schedules".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("site_id", "bigint", false, false),
            col("display_id", "bigint", true, false),
            col("slot_code", "text", false, false),
            col("playlist_name", "text", false, false),
            col("duration_secs", "bigint", false, false),
            col("starts_at", "timestamptz", false, false),
        ],
    };
    let schedules_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_syn_schedules_site_slot".to_string(),
            columns: vec!["site_id".to_string(), "slot_code".to_string()],
        }],
        foreign_keys: vec![
            PgForeignKey {
                name: "fk_syn_schedules_site".to_string(),
                columns: vec!["site_id".to_string()],
                referenced_table: "syn_sites".to_string(),
                referenced_columns: vec!["id".to_string()],
                on_delete: PgFkAction::NoAction,
                on_update: PgFkAction::NoAction,
                deferrable: false,
            },
            PgForeignKey {
                name: "fk_syn_schedules_display".to_string(),
                columns: vec!["display_id".to_string()],
                referenced_table: "syn_displays".to_string(),
                referenced_columns: vec!["id".to_string()],
                on_delete: PgFkAction::NoAction,
                on_update: PgFkAction::NoAction,
                deferrable: false,
            },
        ],
        check_constraints: vec![PgCheckConstraint {
            name: "ck_syn_schedules_duration_pos".to_string(),
            expression: "(duration_secs > 0)".to_string(),
        }],
        indexes: vec![PgIndex {
            name: "idx_syn_schedules_site_id".to_string(),
            columns: vec!["site_id".to_string()],
            unique: false,
            method: "btree".to_string(),
            where_clause: None,
            is_expression: false,
        }],
        identities: vec![identity_id_spec("syn_schedules_id_seq", schedules_n)],
        ..PgTableMetadata::default()
    };
    let schedules_rows: Vec<LogicalRow> = (1..=schedules_n)
        .map(|i| {
            let disp_id = if i % 4 == 0 {
                CellValue::Null
            } else {
                CellValue::Int((((i - 1) % displays_n) + 1) as i64)
            };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("site_id", CellValue::Int((((i - 1) % sites_n) + 1) as i64)),
                ("display_id", disp_id),
                ("slot_code", CellValue::Text(format!("SLOT-{i:06}"))),
                (
                    "playlist_name",
                    CellValue::Text(format!("Synthetic Playlist {}", (i % 7) + 1)),
                ),
                ("duration_secs", CellValue::Int(((i % 10) as i64 + 1) * 60)),
                (
                    "starts_at",
                    CellValue::Timestamp(format!(
                        "2026-01-11T08:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(schedules_tbl, schedules_meta, schedules_rows);

    // 4. pi3_rooms
    let rooms_tbl = PgTable {
        schema: "public".to_string(),
        name: "pi3_rooms".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("room_code", "text", false, false),
            col("display_name", "text", false, false),
            col("floor_num", "bigint", false, false),
            col("capacity", "bigint", false, false),
            col("is_active", "boolean", false, false),
            col("notes", "text", true, false),
            col("created_at", "timestamptz", false, false),
        ],
    };
    let rooms_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_pi3_rooms_room_code".to_string(),
            columns: vec!["room_code".to_string()],
        }],
        check_constraints: vec![
            PgCheckConstraint {
                name: "ck_pi3_rooms_floor_nonneg".to_string(),
                expression: "(floor_num >= 0)".to_string(),
            },
            PgCheckConstraint {
                name: "ck_pi3_rooms_capacity_pos".to_string(),
                expression: "(capacity > 0)".to_string(),
            },
        ],
        identities: vec![identity_id_spec("pi3_rooms_id_seq", rooms_n)],
        ..PgTableMetadata::default()
    };
    let rooms_rows: Vec<LogicalRow> = (1..=rooms_n)
        .map(|i| {
            let notes = match i % 3 {
                0 => CellValue::Null,
                1 => CellValue::Text(String::new()),
                _ => CellValue::Text(format!("note-{i}")),
            };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("room_code", CellValue::Text(format!("ROOM-{i:06}"))),
                (
                    "display_name",
                    CellValue::Text(format!("Synthetic Room {i}")),
                ),
                ("floor_num", CellValue::Int((i % 12) as i64)),
                ("capacity", CellValue::Int(((i % 50) + 1) as i64)),
                ("is_active", CellValue::Bool(i % 2 == 0)),
                ("notes", notes),
                (
                    "created_at",
                    CellValue::Timestamp(format!(
                        "2026-01-01T00:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(rooms_tbl, rooms_meta, rooms_rows);

    // 5. pi3_bookings
    let bookings_tbl = PgTable {
        schema: "public".to_string(),
        name: "pi3_bookings".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("room_id", "bigint", false, false),
            col("booking_ref", "text", false, false),
            col("attendees", "bigint", false, false),
            col("is_confirmed", "boolean", false, false),
            col("screen_label", "text", true, false),
            col("starts_at", "timestamptz", false, false),
        ],
    };
    let bookings_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_pi3_bookings_booking_ref".to_string(),
            columns: vec!["booking_ref".to_string()],
        }],
        foreign_keys: vec![PgForeignKey {
            name: "fk_pi3_bookings_room".to_string(),
            columns: vec!["room_id".to_string()],
            referenced_table: "pi3_rooms".to_string(),
            referenced_columns: vec!["id".to_string()],
            on_delete: PgFkAction::NoAction,
            on_update: PgFkAction::NoAction,
            deferrable: false,
        }],
        check_constraints: vec![PgCheckConstraint {
            name: "ck_pi3_bookings_attendees_pos".to_string(),
            expression: "(attendees > 0)".to_string(),
        }],
        indexes: vec![PgIndex {
            name: "idx_pi3_bookings_room_id".to_string(),
            columns: vec!["room_id".to_string()],
            unique: false,
            method: "btree".to_string(),
            where_clause: None,
            is_expression: false,
        }],
        identities: vec![identity_id_spec("pi3_bookings_id_seq", bookings_n)],
        ..PgTableMetadata::default()
    };
    let bookings_rows: Vec<LogicalRow> = (1..=bookings_n)
        .map(|i| {
            let label = match i % 4 {
                0 => CellValue::Null,
                1 => CellValue::Text(String::new()),
                _ => CellValue::Text(format!("screen-{}", i % 99)),
            };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("room_id", CellValue::Int((((i - 1) % rooms_n) + 1) as i64)),
                ("booking_ref", CellValue::Text(format!("BKG-{i:08}"))),
                ("attendees", CellValue::Int(((i % 20) + 1) as i64)),
                ("is_confirmed", CellValue::Bool(i % 3 != 0)),
                ("screen_label", label),
                (
                    "starts_at",
                    CellValue::Timestamp(format!(
                        "2026-02-01T00:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(bookings_tbl, bookings_meta, bookings_rows);
    Ok(())
}

fn add_beebly_tables(src: &mut SyntheticPgSource, total_rows: usize) -> Result<(), MigrateError> {
    if total_rows < AppProfile::Beebly.min_synthetic_rows() {
        return Err(MigrateError::Incompatible(format!(
            "beeb.ly synthetic profile requires at least {} rows, got {total_rows}",
            AppProfile::Beebly.min_synthetic_rows()
        )));
    }

    let workspaces_n = (total_rows / 20).clamp(2, 50);
    let memberships_n = (total_rows / 10).clamp(2, 200);
    let rem = total_rows - workspaces_n - memberships_n;
    let links_n = (rem / 3).max(2);
    let clicks_n = rem - links_n;

    // 1. syn_workspaces (UNIQUE (workspace_id, region) parent for composite FK)
    let ws_tbl = PgTable {
        schema: "public".to_string(),
        name: "syn_workspaces".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("workspace_id", "text", false, false),
            col("region", "text", false, false),
            col("display_name", "text", false, false),
            col("plan_tier", "text", false, false),
            col("is_active", "boolean", false, false),
            col("created_at", "timestamptz", false, false),
        ],
    };
    let ws_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_syn_workspaces_ws_region".to_string(),
            columns: vec!["workspace_id".to_string(), "region".to_string()],
        }],
        identities: vec![identity_id_spec("syn_workspaces_id_seq", workspaces_n)],
        ..PgTableMetadata::default()
    };
    let ws_rows: Vec<LogicalRow> = (1..=workspaces_n)
        .map(|i| {
            let region = if i % 2 == 1 { "ap-se" } else { "us-east" };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("workspace_id", CellValue::Text(format!("ws-{i:03}"))),
                ("region", CellValue::Text(region.to_string())),
                (
                    "display_name",
                    CellValue::Text(format!("Synthetic Workspace {i}")),
                ),
                (
                    "plan_tier",
                    CellValue::Text(if i % 2 == 0 { "team" } else { "standard" }.to_string()),
                ),
                ("is_active", CellValue::Bool(true)),
                (
                    "created_at",
                    CellValue::Timestamp(format!(
                        "2026-01-01T00:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(ws_tbl, ws_meta, ws_rows);

    // 2. syn_memberships (composite FK (workspace_id, region) with MATCH SIMPLE partial NULLs)
    let mem_tbl = PgTable {
        schema: "public".to_string(),
        name: "syn_memberships".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("workspace_id", "text", true, false),
            col("region", "text", true, false),
            col("member_email", "text", false, false),
            col("role_name", "text", false, false),
            col("joined_at", "timestamptz", false, false),
        ],
    };
    let mem_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_syn_memberships_ws_email".to_string(),
            columns: vec!["workspace_id".to_string(), "member_email".to_string()],
        }],
        foreign_keys: vec![PgForeignKey {
            name: "fk_syn_memberships_ws_region".to_string(),
            columns: vec!["workspace_id".to_string(), "region".to_string()],
            referenced_table: "syn_workspaces".to_string(),
            referenced_columns: vec!["workspace_id".to_string(), "region".to_string()],
            on_delete: PgFkAction::NoAction,
            on_update: PgFkAction::NoAction,
            deferrable: false,
        }],
        identities: vec![identity_id_spec("syn_memberships_id_seq", memberships_n)],
        ..PgTableMetadata::default()
    };
    let mem_rows: Vec<LogicalRow> = (1..=memberships_n)
        .map(|i| {
            let ws_num = ((i - 1) % workspaces_n) + 1;
            let ws_id = format!("ws-{ws_num:03}");
            let region = if ws_num % 2 == 1 { "ap-se" } else { "us-east" };
            let (ws_cell, reg_cell) = match i % 4 {
                1 => (CellValue::Text(ws_id), CellValue::Text(region.to_string())),
                2 => (CellValue::Text(ws_id), CellValue::Null),
                3 => (CellValue::Null, CellValue::Text(region.to_string())),
                _ => (CellValue::Null, CellValue::Null),
            };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("workspace_id", ws_cell),
                ("region", reg_cell),
                (
                    "member_email",
                    CellValue::Text(format!("member-{i}@synthetic.example")),
                ),
                (
                    "role_name",
                    CellValue::Text(if i % 3 == 0 { "editor" } else { "viewer" }.to_string()),
                ),
                (
                    "joined_at",
                    CellValue::Timestamp(format!(
                        "2026-01-03T00:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(mem_tbl, mem_meta, mem_rows);

    // 3. beebly_links
    let links_tbl = PgTable {
        schema: "public".to_string(),
        name: "beebly_links".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("slug", "text", false, false),
            col("target_url", "text", false, false),
            col("is_enabled", "boolean", false, false),
            col("campaign_tag", "text", true, false),
            col("click_limit", "bigint", false, false),
            col("created_at", "timestamptz", false, false),
        ],
    };
    let links_meta = PgTableMetadata {
        unique_constraints: vec![PgUniqueConstraint {
            name: "uq_beebly_links_slug".to_string(),
            columns: vec!["slug".to_string()],
        }],
        check_constraints: vec![PgCheckConstraint {
            name: "ck_beebly_links_limit_nonneg".to_string(),
            expression: "(click_limit >= 0)".to_string(),
        }],
        identities: vec![identity_id_spec("beebly_links_id_seq", links_n)],
        ..PgTableMetadata::default()
    };
    let links_rows: Vec<LogicalRow> = (1..=links_n)
        .map(|i| {
            let tag = match i % 5 {
                0 => CellValue::Null,
                1 => CellValue::Text(String::new()),
                _ => CellValue::Text(format!("cmp-{}", i % 25)),
            };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("slug", CellValue::Text(format!("syn-{i:08}"))),
                (
                    "target_url",
                    CellValue::Text(format!("https://synthetic.example/dest/{i}")),
                ),
                ("is_enabled", CellValue::Bool(i % 10 != 0)),
                ("campaign_tag", tag),
                ("click_limit", CellValue::Int((i % 10_000) as i64)),
                (
                    "created_at",
                    CellValue::Timestamp(format!(
                        "2026-03-01T00:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(links_tbl, links_meta, links_rows);

    // 4. beebly_clicks
    let clicks_tbl = PgTable {
        schema: "public".to_string(),
        name: "beebly_clicks".to_string(),
        has_triggers: false,
        columns: vec![
            col("id", "bigint", false, true),
            col("link_id", "bigint", false, false),
            col("referrer", "text", true, false),
            col("is_bot", "boolean", false, false),
            col("latency_ms", "bigint", false, false),
            col("clicked_at", "timestamptz", false, false),
        ],
    };
    let clicks_meta = PgTableMetadata {
        foreign_keys: vec![PgForeignKey {
            name: "fk_beebly_clicks_link".to_string(),
            columns: vec!["link_id".to_string()],
            referenced_table: "beebly_links".to_string(),
            referenced_columns: vec!["id".to_string()],
            on_delete: PgFkAction::NoAction,
            on_update: PgFkAction::NoAction,
            deferrable: false,
        }],
        check_constraints: vec![PgCheckConstraint {
            name: "ck_beebly_clicks_latency_nonneg".to_string(),
            expression: "(latency_ms >= 0)".to_string(),
        }],
        indexes: vec![PgIndex {
            name: "idx_beebly_clicks_link_id".to_string(),
            columns: vec!["link_id".to_string()],
            unique: false,
            method: "btree".to_string(),
            where_clause: None,
            is_expression: false,
        }],
        identities: vec![identity_id_spec("beebly_clicks_id_seq", clicks_n)],
        ..PgTableMetadata::default()
    };
    let clicks_rows: Vec<LogicalRow> = (1..=clicks_n)
        .map(|i| {
            let referrer = match i % 3 {
                0 => CellValue::Null,
                1 => CellValue::Text(String::new()),
                _ => CellValue::Text(format!("https://ref.example/{}", i % 50)),
            };
            row_of([
                ("id", CellValue::Int(i as i64)),
                ("link_id", CellValue::Int((((i - 1) % links_n) + 1) as i64)),
                ("referrer", referrer),
                ("is_bot", CellValue::Bool(i % 5 == 0)),
                ("latency_ms", CellValue::Int((i % 5_000) as i64)),
                (
                    "clicked_at",
                    CellValue::Timestamp(format!(
                        "2026-04-01T00:{:02}:{:02}Z",
                        (i / 60) % 60,
                        i % 60
                    )),
                ),
            ])
        })
        .collect();
    src.add_table_with_metadata(clicks_tbl, clicks_meta, clicks_rows);

    // 5. beebly_audit_seq (standalone sequence, INCREMENT BY 5, pre-advanced to 5005)
    src.add_sequence(PgSequence {
        schema: "public".to_string(),
        name: "beebly_audit_seq".to_string(),
        start_value: 5000,
        increment_by: 5,
        min_value: Some(5000),
        max_value: None,
        cycle: false,
        last_value: Some(5005),
        is_called: true,
    });
    Ok(())
}

/// Builds a complete 100% synthetic `PI3` source (`syn_sites`, `syn_displays`, `syn_schedules`,
/// `pi3_rooms`, `pi3_bookings`).
pub fn build_pi3_synthetic_source(total_rows: usize) -> Result<SyntheticPgSource, MigrateError> {
    let mut src = SyntheticPgSource::new();
    add_pi3_tables(&mut src, total_rows)?;
    Ok(src)
}

/// Builds a complete 100% synthetic `beeb.ly` source (`syn_workspaces`, `syn_memberships`,
/// `beebly_links`, `beebly_clicks`, `beebly_audit_seq`).
pub fn build_beebly_synthetic_source(total_rows: usize) -> Result<SyntheticPgSource, MigrateError> {
    let mut src = SyntheticPgSource::new();
    add_beebly_tables(&mut src, total_rows)?;
    Ok(src)
}

/// Builds a complete 100% synthetic source for any [`AppProfile`].
pub fn build_profile_synthetic_source(
    profile: AppProfile,
    total_rows: usize,
) -> Result<SyntheticPgSource, MigrateError> {
    match profile {
        AppProfile::Pi3 => build_pi3_synthetic_source(total_rows),
        AppProfile::Beebly => build_beebly_synthetic_source(total_rows),
        AppProfile::Combined => {
            if total_rows < AppProfile::Combined.min_synthetic_rows() {
                return Err(MigrateError::Incompatible(format!(
                    "combined synthetic profile requires at least {} rows, got {total_rows}",
                    AppProfile::Combined.min_synthetic_rows()
                )));
            }
            let pi3_rows = total_rows / 2;
            let beebly_rows = total_rows - pi3_rows;
            let mut src = SyntheticPgSource::new();
            add_pi3_tables(&mut src, pi3_rows)?;
            add_beebly_tables(&mut src, beebly_rows)?;
            Ok(src)
        }
    }
}

/// Computes a per-application schema compatibility assessment and separate DDL fingerprint.
pub fn assess_profile_compatibility(
    profile: AppProfile,
) -> Result<ProfileAssessment, MigrateError> {
    let src = build_profile_synthetic_source(profile, profile.min_synthetic_rows())?;
    let compatibility = assess_compatibility(&src)?;
    let schema_fingerprint = schema_fingerprint_sha256(&src)?;
    let table_order = topological_table_order(&src)?;
    let mut governance_flags = BTreeMap::new();
    governance_flags.insert(
        "production_migration_authorization".to_string(),
        PRODUCTION_MIGRATION_STATUS.to_string(),
    );
    governance_flags.insert(
        "sessions_management".to_string(),
        SESSIONS_MANAGEMENT_STATUS.to_string(),
    );
    governance_flags.insert(
        "pg_native_rls_roles_grants".to_string(),
        "0A000_UNSUPPORTED".to_string(),
    );
    governance_flags.insert(
        "data_classification".to_string(),
        "100_PERCENT_SYNTHETIC_ANONYMIZED".to_string(),
    );

    Ok(ProfileAssessment {
        profile,
        schema_suite: profile.schema_suite_name().to_string(),
        schema_fingerprint_sha256: schema_fingerprint,
        table_order,
        standalone_sequences: profile
            .standalone_sequences()
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        compatibility,
        governance_flags,
    })
}

/// Computes separate deterministic DDL fingerprints for `pi3`, `beebly`, and `combined`.
pub fn compute_separate_profile_fingerprints() -> Result<ProfileFingerprintPair, MigrateError> {
    let pi3 = assess_profile_compatibility(AppProfile::Pi3)?;
    let beebly = assess_profile_compatibility(AppProfile::Beebly)?;
    let combined = assess_profile_compatibility(AppProfile::Combined)?;
    Ok(ProfileFingerprintPair {
        pi3_schema_fingerprint_sha256: pi3.schema_fingerprint_sha256,
        beebly_schema_fingerprint_sha256: beebly.schema_fingerprint_sha256,
        combined_schema_fingerprint_sha256: combined.schema_fingerprint_sha256,
        production_migration_authorization: PRODUCTION_MIGRATION_STATUS.to_string(),
        sessions_management_status: SESSIONS_MANAGEMENT_STATUS.to_string(),
    })
}

/// Captures per-table canonical SHA-256 source snapshots across every table exposed by `source`.
pub fn capture_source_table_digests(
    source: &dyn SourceCatalogReader,
) -> Result<BTreeMap<String, TableSourceDigestSnapshot>, MigrateError> {
    let mut out = BTreeMap::new();
    for tbl in source.list_tables()? {
        let count = source.count_rows(&tbl)?;
        let rows = source.fetch_batch(&tbl, 0, count.max(1))?;
        let (sha, _) = table_sha256(&rows);
        out.insert(
            tbl,
            TableSourceDigestSnapshot {
                row_count: rows.len(),
                sha256: sha,
            },
        );
    }
    Ok(out)
}

/// Generalized fail-closed snapshot drift check across every table in `saved` (not only `beebly_clicks`).
pub fn verify_no_source_snapshot_drift(
    saved: &BTreeMap<String, TableSourceDigestSnapshot>,
    current: &dyn SourceCatalogReader,
) -> Result<(), MigrateError> {
    let current_digests = capture_source_table_digests(current)?;
    if saved.len() != current_digests.len() {
        return Err(MigrateError::CheckpointIntegrity(format!(
            "source snapshot table count drifted: saved={}, current={}",
            saved.len(),
            current_digests.len()
        )));
    }
    for (tbl, expected) in saved {
        match current_digests.get(tbl) {
            Some(actual) if actual == expected => {}
            Some(actual) => {
                return Err(MigrateError::CheckpointIntegrity(format!(
                    "source_digest_mismatch table={tbl} saved_rows={} saved_sha256={} current_rows={} current_sha256={}",
                    expected.row_count, expected.sha256, actual.row_count, actual.sha256
                )));
            }
            None => {
                return Err(MigrateError::CheckpointIntegrity(format!(
                    "source snapshot missing table '{tbl}' on resume"
                )));
            }
        }
    }
    Ok(())
}

/// Deterministic profile-subset digest (distinct from DDL `schema_fingerprint_sha256`).
pub fn profile_data_digest_sha256(
    snapshots: &BTreeMap<String, TableSourceDigestSnapshot>,
) -> String {
    let mut buf = String::from("varta-profile-data-digest-v1\n");
    for (tbl, snap) in snapshots {
        buf.push_str(&format!("{tbl}:{}:{}\n", snap.row_count, snap.sha256));
    }
    sha256_hex(buf.as_bytes())
}

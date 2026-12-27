//! Dual-read shadow-query harness contract (`P07`, `0.000%` mismatch gate).
//!
//! Compares canonicalized source and target query results while preserving exact distinction
//! between `CellValue::Null` and `CellValue::Text("")` and reporting explicit per-row/digest diffs.

use std::collections::BTreeMap;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use varta_engine_adapter::{AdapterQueryResult, AdapterSession, Params};

use crate::engine_bridge::value_to_cell;
use crate::pipeline::{diff_row_digests, row_sha256, table_sha256};
use crate::profiles::AppProfile;
use crate::schema::{CellValue, LogicalRow, MigrateError};

/// Default deterministic shadow mismatch threshold (`0.000%`).
pub const SHADOW_ZERO_MISMATCH_THRESHOLD_PCT: f64 = 0.0;

/// Declarative dual-read query pair comparing source and target responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowQueryPair {
    pub query_id: String,
    pub app_profile: AppProfile,
    pub description: String,
    pub source_sql: String,
    pub target_sql: String,
    pub order_sensitive: bool,
    pub compare_null_vs_empty: bool,
}

/// Explicit mismatch detail recorded when source and target responses diverge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowQueryDiff {
    pub kind: String,
    pub row_index: Option<usize>,
    pub detail: String,
    pub source_row_sha256: Option<String>,
    pub target_row_sha256: Option<String>,
}

/// Comparison result for a single [`ShadowQueryPair`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowComparisonResult {
    pub query_id: String,
    pub matched: bool,
    pub source_row_count: usize,
    pub target_row_count: usize,
    pub mismatch_count: usize,
    pub mismatch_rate_pct: f64,
    pub diffs: Vec<ShadowQueryDiff>,
    pub source_latency_ms: Option<u128>,
    pub target_latency_ms: Option<u128>,
}

/// Aggregated report produced by evaluating a shadow-read query suite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowHarnessReport {
    pub app_profile: AppProfile,
    pub total_queries: usize,
    pub matched_queries: usize,
    pub mismatched_queries: usize,
    pub total_row_mismatches: usize,
    pub mismatch_rate_pct: f64,
    pub threshold_pct: f64,
    pub passed: bool,
    pub results: Vec<ShadowComparisonResult>,
}

impl ShadowHarnessReport {
    pub fn to_json_pretty(&self) -> Result<String, MigrateError> {
        Ok(serde_json::to_string_pretty(self)?)
    }
}

/// Standard synthetic shadow-read query pairs for the full `PI3` profile.
pub fn default_pi3_shadow_queries() -> Vec<ShadowQueryPair> {
    vec![
        ShadowQueryPair {
            query_id: "pi3_room_availability_cursor".to_string(),
            app_profile: AppProfile::Pi3,
            description: "Ordered room availability cursor pagination with NULL vs empty notes"
                .to_string(),
            source_sql: "SELECT id, room_code, capacity, is_active, notes FROM pi3_rooms WHERE id > 0 ORDER BY id ASC LIMIT 50;".to_string(),
            target_sql: "SELECT id, room_code, capacity, is_active, notes FROM pi3_rooms WHERE id > 0 ORDER BY id ASC LIMIT 50;".to_string(),
            order_sensitive: true,
            compare_null_vs_empty: true,
        },
        ShadowQueryPair {
            query_id: "pi3_schedule_listings_by_site".to_string(),
            app_profile: AppProfile::Pi3,
            description: "Schedule listings ordered deterministically by id with nullable display_id".to_string(),
            source_sql: "SELECT id, site_id, display_id, slot_code, duration_secs FROM syn_schedules ORDER BY id ASC LIMIT 50;".to_string(),
            target_sql: "SELECT id, site_id, display_id, slot_code, duration_secs FROM syn_schedules ORDER BY id ASC LIMIT 50;".to_string(),
            order_sensitive: true,
            compare_null_vs_empty: true,
        },
        ShadowQueryPair {
            query_id: "pi3_display_heartbeat_null_vs_empty".to_string(),
            app_profile: AppProfile::Pi3,
            description: "Display heartbeat telemetry preserving NULL vs empty string".to_string(),
            source_sql: "SELECT id, site_id, display_code, is_online, last_heartbeat_label FROM syn_displays ORDER BY id ASC LIMIT 50;".to_string(),
            target_sql: "SELECT id, site_id, display_code, is_online, last_heartbeat_label FROM syn_displays ORDER BY id ASC LIMIT 50;".to_string(),
            order_sensitive: true,
            compare_null_vs_empty: true,
        },
        ShadowQueryPair {
            query_id: "pi3_confirmed_bookings_utc".to_string(),
            app_profile: AppProfile::Pi3,
            description: "Confirmed bookings preserving UTC timestamps and NULL vs empty screen_label".to_string(),
            source_sql: "SELECT id, room_id, booking_ref, attendees, is_confirmed, screen_label, starts_at FROM pi3_bookings ORDER BY id ASC LIMIT 50;".to_string(),
            target_sql: "SELECT id, room_id, booking_ref, attendees, is_confirmed, screen_label, starts_at FROM pi3_bookings ORDER BY id ASC LIMIT 50;".to_string(),
            order_sensitive: true,
            compare_null_vs_empty: true,
        },
    ]
}

/// Standard synthetic shadow-read query pairs for the full `beeb.ly` profile.
pub fn default_beebly_shadow_queries() -> Vec<ShadowQueryPair> {
    vec![
        ShadowQueryPair {
            query_id: "beebly_slug_lookup_exact".to_string(),
            app_profile: AppProfile::Beebly,
            description: "Ordered link lookup preserving NULL vs empty campaign_tag".to_string(),
            source_sql: "SELECT id, slug, target_url, is_enabled, campaign_tag, click_limit FROM beebly_links ORDER BY id ASC LIMIT 50;".to_string(),
            target_sql: "SELECT id, slug, target_url, is_enabled, campaign_tag, click_limit FROM beebly_links ORDER BY id ASC LIMIT 50;".to_string(),
            order_sensitive: true,
            compare_null_vs_empty: true,
        },
        ShadowQueryPair {
            query_id: "beebly_workspaces_listing".to_string(),
            app_profile: AppProfile::Beebly,
            description: "Workspace listing ordered by id".to_string(),
            source_sql: "SELECT id, workspace_id, region, plan_tier, is_active FROM syn_workspaces ORDER BY id ASC LIMIT 50;".to_string(),
            target_sql: "SELECT id, workspace_id, region, plan_tier, is_active FROM syn_workspaces ORDER BY id ASC LIMIT 50;".to_string(),
            order_sensitive: true,
            compare_null_vs_empty: true,
        },
        ShadowQueryPair {
            query_id: "beebly_memberships_match_simple_null_vs_empty".to_string(),
            app_profile: AppProfile::Beebly,
            description: "Memberships preserving partial NULL composite FK keys".to_string(),
            source_sql: "SELECT id, workspace_id, region, member_email, role_name FROM syn_memberships ORDER BY id ASC LIMIT 50;".to_string(),
            target_sql: "SELECT id, workspace_id, region, member_email, role_name FROM syn_memberships ORDER BY id ASC LIMIT 50;".to_string(),
            order_sensitive: true,
            compare_null_vs_empty: true,
        },
        ShadowQueryPair {
            query_id: "beebly_clicks_cursor_pagination".to_string(),
            app_profile: AppProfile::Beebly,
            description: "Cursor-paginated click analytics preserving NULL vs empty referrer and latency".to_string(),
            source_sql: "SELECT id, link_id, referrer, is_bot, latency_ms, clicked_at FROM beebly_clicks WHERE id > 0 ORDER BY id ASC LIMIT 50;".to_string(),
            target_sql: "SELECT id, link_id, referrer, is_bot, latency_ms, clicked_at FROM beebly_clicks WHERE id > 0 ORDER BY id ASC LIMIT 50;".to_string(),
            order_sensitive: true,
            compare_null_vs_empty: true,
        },
    ]
}

fn validate_threshold(threshold_pct: f64) -> Result<(), MigrateError> {
    if !threshold_pct.is_finite() || !(0.0..=100.0).contains(&threshold_pct) {
        return Err(MigrateError::ReconciliationMismatch(format!(
            "invalid shadow mismatch threshold_pct={threshold_pct}; expected finite 0.0..=100.0"
        )));
    }
    Ok(())
}

fn canonicalize_for_compare(row: &LogicalRow, compare_null_vs_empty: bool) -> LogicalRow {
    if compare_null_vs_empty {
        return row.clone();
    }
    row.iter()
        .map(|(k, v)| {
            let norm = match v {
                CellValue::Text(s) if s.is_empty() => CellValue::Null,
                other => other.clone(),
            };
            (k.clone(), norm)
        })
        .collect()
}

fn describe_row_diff(src: &LogicalRow, tgt: &LogicalRow) -> String {
    let mut keys: Vec<&String> = src.keys().chain(tgt.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut parts = Vec::new();
    for k in keys {
        let sv = src.get(k);
        let tv = tgt.get(k);
        if sv != tv {
            parts.push(format!("{k}: src={sv:?} tgt={tv:?}"));
        }
    }
    parts.join(", ")
}

/// Compares a single source/target query result pair canonically and emits explicit diffs.
pub fn compare_shadow_results(
    pair: &ShadowQueryPair,
    source_rows: &[LogicalRow],
    target_rows: &[LogicalRow],
    source_latency_ms: Option<u128>,
    target_latency_ms: Option<u128>,
) -> ShadowComparisonResult {
    let src_norm: Vec<LogicalRow> = source_rows
        .iter()
        .map(|r| canonicalize_for_compare(r, pair.compare_null_vs_empty))
        .collect();
    let tgt_norm: Vec<LogicalRow> = target_rows
        .iter()
        .map(|r| canonicalize_for_compare(r, pair.compare_null_vs_empty))
        .collect();

    let mut diffs = Vec::new();
    let mismatch_count = if pair.order_sensitive {
        let max_len = src_norm.len().max(tgt_norm.len());
        let mut mismatches = 0usize;
        for i in 0..max_len {
            match (src_norm.get(i), tgt_norm.get(i)) {
                (Some(s), Some(t)) => {
                    let s_sha = row_sha256(s);
                    let t_sha = row_sha256(t);
                    if s_sha != t_sha {
                        mismatches += 1;
                        if diffs.len() < 16 {
                            diffs.push(ShadowQueryDiff {
                                kind: "row_value_mismatch".to_string(),
                                row_index: Some(i),
                                detail: describe_row_diff(s, t),
                                source_row_sha256: Some(s_sha),
                                target_row_sha256: Some(t_sha),
                            });
                        }
                    }
                }
                (Some(s), None) => {
                    mismatches += 1;
                    if diffs.len() < 16 {
                        diffs.push(ShadowQueryDiff {
                            kind: "missing_target_row".to_string(),
                            row_index: Some(i),
                            detail: "row present in source but missing in target".to_string(),
                            source_row_sha256: Some(row_sha256(s)),
                            target_row_sha256: None,
                        });
                    }
                }
                (None, Some(t)) => {
                    mismatches += 1;
                    if diffs.len() < 16 {
                        diffs.push(ShadowQueryDiff {
                            kind: "extra_target_row".to_string(),
                            row_index: Some(i),
                            detail: "row present in target but missing in source".to_string(),
                            source_row_sha256: None,
                            target_row_sha256: Some(row_sha256(t)),
                        });
                    }
                }
                (None, None) => {}
            }
        }
        mismatches
    } else {
        let (_, src_digests) = table_sha256(&src_norm);
        let (_, tgt_digests) = table_sha256(&tgt_norm);
        let (missing, extra, sample_missing, sample_extra) =
            diff_row_digests(&src_digests, &tgt_digests);
        for d in sample_missing {
            diffs.push(ShadowQueryDiff {
                kind: "missing_target_row_digest".to_string(),
                row_index: None,
                detail: "digest present in source multiset but missing in target".to_string(),
                source_row_sha256: Some(d),
                target_row_sha256: None,
            });
        }
        for d in sample_extra {
            diffs.push(ShadowQueryDiff {
                kind: "extra_target_row_digest".to_string(),
                row_index: None,
                detail: "digest present in target multiset but missing in source".to_string(),
                source_row_sha256: None,
                target_row_sha256: Some(d),
            });
        }
        missing.saturating_add(extra)
    };

    let denom = src_norm.len().max(tgt_norm.len()).max(1);
    let mismatch_rate_pct = (mismatch_count as f64) * 100.0 / (denom as f64);

    ShadowComparisonResult {
        query_id: pair.query_id.clone(),
        matched: mismatch_count == 0,
        source_row_count: src_norm.len(),
        target_row_count: tgt_norm.len(),
        mismatch_count,
        mismatch_rate_pct,
        diffs,
        source_latency_ms,
        target_latency_ms,
    }
}

/// Evaluates an entire shadow-read query suite and fails closed on empty suites or invalid thresholds.
pub fn evaluate_shadow_suite(
    profile: AppProfile,
    pairs: &[ShadowQueryPair],
    source_outputs: &BTreeMap<String, Vec<LogicalRow>>,
    target_outputs: &BTreeMap<String, Vec<LogicalRow>>,
    threshold_pct: f64,
) -> Result<ShadowHarnessReport, MigrateError> {
    validate_threshold(threshold_pct)?;
    if pairs.is_empty() {
        return Err(MigrateError::ReconciliationMismatch(
            "shadow query suite must not be empty".to_string(),
        ));
    }

    let mut results = Vec::with_capacity(pairs.len());
    let mut matched_queries = 0usize;
    let mut mismatched_queries = 0usize;
    let mut total_row_mismatches = 0usize;

    for pair in pairs {
        let src_rows = source_outputs.get(&pair.query_id).ok_or_else(|| {
            MigrateError::ReconciliationMismatch(format!(
                "missing source output for shadow query '{}'",
                pair.query_id
            ))
        })?;
        let tgt_rows = target_outputs.get(&pair.query_id).ok_or_else(|| {
            MigrateError::ReconciliationMismatch(format!(
                "missing target output for shadow query '{}'",
                pair.query_id
            ))
        })?;
        let cmp = compare_shadow_results(pair, src_rows, tgt_rows, None, None);
        if cmp.matched {
            matched_queries += 1;
        } else {
            mismatched_queries += 1;
            total_row_mismatches = total_row_mismatches.saturating_add(cmp.mismatch_count);
        }
        results.push(cmp);
    }

    let mismatch_rate_pct = (mismatched_queries as f64) * 100.0 / (pairs.len() as f64);
    let passed = mismatched_queries == 0 && mismatch_rate_pct <= threshold_pct;

    Ok(ShadowHarnessReport {
        app_profile: profile,
        total_queries: pairs.len(),
        matched_queries,
        mismatched_queries,
        total_row_mismatches,
        mismatch_rate_pct,
        threshold_pct,
        passed,
        results,
    })
}

/// Executes the target side of each [`ShadowQueryPair`] against a live `varta-core`
/// [`AdapterSession`] and compares canonical rows against caller-supplied source results.
pub async fn run_shadow_suite_against_engine(
    profile: AppProfile,
    pairs: &[ShadowQueryPair],
    source_outputs: &BTreeMap<String, Vec<LogicalRow>>,
    session: &mut AdapterSession,
    threshold_pct: f64,
) -> Result<ShadowHarnessReport, MigrateError> {
    validate_threshold(threshold_pct)?;
    if pairs.is_empty() {
        return Err(MigrateError::ReconciliationMismatch(
            "shadow query suite must not be empty".to_string(),
        ));
    }

    let mut results = Vec::with_capacity(pairs.len());
    let mut matched_queries = 0usize;
    let mut mismatched_queries = 0usize;
    let mut total_row_mismatches = 0usize;

    for pair in pairs {
        let src_rows = source_outputs.get(&pair.query_id).ok_or_else(|| {
            MigrateError::ReconciliationMismatch(format!(
                "missing source output for shadow query '{}'",
                pair.query_id
            ))
        })?;
        let t0 = Instant::now();
        let res = session
            .execute_sql(&pair.target_sql, Params::new())
            .await
            .map_err(|e| {
                MigrateError::Target(format!("shadow query '{}' failed: {e}", pair.query_id))
            })?;
        let target_latency_ms = t0.elapsed().as_millis();
        let tgt_rows: Vec<LogicalRow> = match res {
            AdapterQueryResult::Rows { rows, .. } => rows
                .into_iter()
                .map(|r| r.into_iter().map(|(k, v)| (k, value_to_cell(&v))).collect())
                .collect(),
            other => {
                return Err(MigrateError::Target(format!(
                    "shadow query '{}' expected row result, got {other:?}",
                    pair.query_id
                )));
            }
        };

        let cmp = compare_shadow_results(pair, src_rows, &tgt_rows, None, Some(target_latency_ms));
        if cmp.matched {
            matched_queries += 1;
        } else {
            mismatched_queries += 1;
            total_row_mismatches = total_row_mismatches.saturating_add(cmp.mismatch_count);
        }
        results.push(cmp);
    }

    let mismatch_rate_pct = (mismatched_queries as f64) * 100.0 / (pairs.len() as f64);
    let passed = mismatched_queries == 0 && mismatch_rate_pct <= threshold_pct;

    Ok(ShadowHarnessReport {
        app_profile: profile,
        total_queries: pairs.len(),
        matched_queries,
        mismatched_queries,
        total_row_mismatches,
        mismatch_rate_pct,
        threshold_pct,
        passed,
        results,
    })
}

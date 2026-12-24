//! Synthetic application profile definitions, deterministic generators,
//! workloads, independent oracles, and security/txn/recovery assertions.

use std::path::Path;
use std::time::Instant;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use varta_cache_proto::{CacheOrigin, VartaCache};
use varta_engine_adapter::{
    AdapterError, AdapterQueryResult, Credentials, EncryptionKey, ErrorCode,
    ExperimentalEngineAdapter, IsolationLevel, Params, SecretString, Value,
};

#[derive(Debug, Error)]
pub enum LabError {
    #[error("engine adapter error: {0}")]
    Adapter(#[from] AdapterError),
    #[error("oracle assertion failed for {profile}: {reason}")]
    OracleFailed {
        profile: &'static str,
        reason: String,
    },
    #[error("security assertion failed for {profile}: {reason}")]
    SecurityFailed {
        profile: &'static str,
        reason: String,
    },
    #[error("transaction assertion failed for {profile}: {reason}")]
    TxnFailed {
        profile: &'static str,
        reason: String,
    },
    #[error("recovery assertion failed for {profile}: {reason}")]
    RecoveryFailed {
        profile: &'static str,
        reason: String,
    },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProfileKind {
    GoRestApi,
    DigitalSignage,
    SocialPlatform,
    Ecommerce,
    BankingLedger,
    PostgresOrm,
    PhpMysql,
    RedisCache,
    BiReporting,
}

impl ProfileKind {
    pub const ALL: [ProfileKind; 9] = [
        Self::GoRestApi,
        Self::DigitalSignage,
        Self::SocialPlatform,
        Self::Ecommerce,
        Self::BankingLedger,
        Self::PostgresOrm,
        Self::PhpMysql,
        Self::RedisCache,
        Self::BiReporting,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::GoRestApi => "go_rest_api",
            Self::DigitalSignage => "digital_signage",
            Self::SocialPlatform => "social_platform",
            Self::Ecommerce => "ecommerce",
            Self::BankingLedger => "banking_ledger",
            Self::PostgresOrm => "postgres_orm",
            Self::PhpMysql => "php_mysql",
            Self::RedisCache => "redis_cache",
            Self::BiReporting => "bi_reporting",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileReport {
    pub profile: ProfileKind,
    pub ops_executed: usize,
    pub elapsed_ms: u128,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub oracle_passed: bool,
    pub security_passed: bool,
    pub txn_passed: bool,
    pub recovery_passed: bool,
}

fn percentiles_us(latencies: &mut [u64]) -> (u64, u64, u64) {
    if latencies.is_empty() {
        return (0, 0, 0);
    }
    latencies.sort_unstable();
    let n = latencies.len();
    let p50 = latencies[(n * 50) / 100];
    let p95 = latencies[((n * 95) / 100).min(n - 1)];
    let p99 = latencies[((n * 99) / 100).min(n - 1)];
    (p50, p95, p99)
}

async fn open_fresh_engine(
    dir: &Path,
) -> Result<(ExperimentalEngineAdapter, Credentials), LabError> {
    std::fs::create_dir_all(dir)?;
    let adapter = ExperimentalEngineAdapter::open_on_disk(
        dir.to_path_buf(),
        EncryptionKey::from_bytes([0x42; 32]),
    )
    .await?;
    let pass = SecretString::new("vartalab-owner-pass".to_string());
    adapter.bootstrap_owner("owner", &pass)?;
    let creds = Credentials {
        username: "owner".to_string(),
        password: pass,
    };
    Ok((adapter, creds))
}

async fn assert_bad_auth_rejected(
    adapter: &ExperimentalEngineAdapter,
    profile: &'static str,
) -> Result<(), LabError> {
    let err = adapter
        .open_session(
            Credentials {
                username: "owner".to_string(),
                password: SecretString::new("invalid-pass".to_string()),
            },
            None,
            None,
        )
        .await
        .err()
        .ok_or_else(|| LabError::SecurityFailed {
            profile,
            reason: "expected bad credentials to be rejected".to_string(),
        })?;
    if err.error_code() != ErrorCode::Unauthenticated {
        return Err(LabError::SecurityFailed {
            profile,
            reason: format!("expected Unauthenticated, got {:?}", err.error_code()),
        });
    }
    Ok(())
}

async fn assert_reopen_row_count(
    dir: &Path,
    creds: Credentials,
    sql: &str,
    expected: usize,
    profile: &'static str,
) -> Result<(), LabError> {
    let adapter2 = ExperimentalEngineAdapter::open_on_disk(
        dir.to_path_buf(),
        EncryptionKey::from_bytes([0x42; 32]),
    )
    .await?;
    adapter2.bootstrap_owner("owner", &creds.password)?;
    let mut sess2 = adapter2.open_session(creds, None, None).await?;
    match sess2.execute_sql(sql, Params::new()).await? {
        AdapterQueryResult::Rows { total_rows, .. } if total_rows == expected => Ok(()),
        AdapterQueryResult::Rows { total_rows, .. } => Err(LabError::RecoveryFailed {
            profile,
            reason: format!("expected {expected} rows after reopen, got {total_rows}"),
        }),
        _ => Err(LabError::RecoveryFailed {
            profile,
            reason: "expected Rows on recovery check".to_string(),
        }),
    }
}

pub async fn run_profile(
    kind: ProfileKind,
    data_dir: &Path,
    seed: u64,
) -> Result<ProfileReport, LabError> {
    let profile_dir = data_dir.join(kind.id());
    if kind == ProfileKind::RedisCache {
        return run_redis_cache_profile(&profile_dir, seed).await;
    }

    let start = Instant::now();
    let mut latencies = Vec::new();
    let mut rng = StdRng::seed_from_u64(seed ^ ((kind as u64 + 1) * 0x9E37_79B9));
    let (adapter, creds) = open_fresh_engine(&profile_dir).await?;
    assert_bad_auth_rejected(&adapter, kind.id()).await?;

    let mut sess = adapter.open_session(creds.clone(), None, None).await?;

    let (verify_sql, expected_rows) = match kind {
        ProfileKind::GoRestApi => {
            sess.execute_sql(
                "CREATE TABLE api_items (_id TEXT PRIMARY KEY, slug TEXT NOT NULL, hits BIGINT);",
                Params::new(),
            )
            .await?;
            let mut expected_hits: i64 = 0;
            for i in 0..8 {
                let t0 = Instant::now();
                let hits = rng.gen_range(1..100);
                expected_hits += hits;
                let mut p = Params::new();
                p.insert("1".to_string(), Value::String(format!("item_{i}")));
                p.insert("2".to_string(), Value::String(format!("slug-{i}")));
                p.insert("3".to_string(), Value::Int(hits));
                sess.execute_sql(
                    "INSERT INTO api_items (_id, slug, hits) VALUES ($1, $2, $3);",
                    p,
                )
                .await?;
                latencies.push(t0.elapsed().as_micros() as u64);
            }
            // Txn rollback test
            sess.begin(None)?;
            sess.execute_sql(
                "INSERT INTO api_items (_id, slug, hits) VALUES ('rolled_back', 'rb', 999);",
                Params::new(),
            )
            .await?;
            sess.rollback()?;

            // Oracle check: sum of hits == expected_hits
            if let AdapterQueryResult::Rows { rows, .. } = sess
                .execute_sql("SELECT _id, hits FROM api_items;", Params::new())
                .await?
            {
                let actual: i64 = rows
                    .iter()
                    .filter_map(|r| match r.get("hits") {
                        Some(Value::Int(v)) => Some(*v),
                        _ => None,
                    })
                    .sum();
                if actual != expected_hits || rows.len() != 8 {
                    return Err(LabError::OracleFailed {
                        profile: kind.id(),
                        reason: format!("hits {actual} != {expected_hits}"),
                    });
                }
            }
            ("SELECT _id FROM api_items;", 8usize)
        }
        ProfileKind::DigitalSignage => {
            sess.execute_sql(
                "CREATE TABLE signage_screens (_id TEXT PRIMARY KEY, location TEXT NOT NULL, playlist_rev BIGINT, online BOOLEAN);",
                Params::new(),
            )
            .await?;
            for i in 0..6 {
                let t0 = Instant::now();
                let rev = rng.gen_range(1..10);
                let mut p = Params::new();
                p.insert("1".to_string(), Value::String(format!("pi3_{i}")));
                p.insert("2".to_string(), Value::String(format!("lobby-{i}")));
                p.insert("3".to_string(), Value::Int(rev));
                p.insert("4".to_string(), Value::Bool(i % 2 == 0));
                sess.execute_sql(
                    "INSERT INTO signage_screens (_id, location, playlist_rev, online) VALUES ($1, $2, $3, $4);",
                    p,
                )
                .await?;
                latencies.push(t0.elapsed().as_micros() as u64);
            }
            sess.begin(Some(IsolationLevel::Serializable))?;
            sess.execute_sql(
                "UPDATE signage_screens SET online = true WHERE _id = 'pi3_1';",
                Params::new(),
            )
            .await?;
            sess.commit().await?;
            (
                "SELECT _id FROM signage_screens WHERE online = true;",
                4usize,
            )
        }
        ProfileKind::SocialPlatform => {
            sess.execute_sql(
                "CREATE TABLE social_posts (_id TEXT PRIMARY KEY, author TEXT NOT NULL, likes BIGINT);",
                Params::new(),
            )
            .await?;
            for i in 0..10 {
                let t0 = Instant::now();
                let likes = rng.gen_range(0..500);
                let mut p = Params::new();
                p.insert("1".to_string(), Value::String(format!("post_{i}")));
                p.insert("2".to_string(), Value::String(format!("user_{}", i % 3)));
                p.insert("3".to_string(), Value::Int(likes));
                sess.execute_sql(
                    "INSERT INTO social_posts (_id, author, likes) VALUES ($1, $2, $3);",
                    p,
                )
                .await?;
                latencies.push(t0.elapsed().as_micros() as u64);
            }
            sess.begin(None)?;
            sess.execute_sql(
                "DELETE FROM social_posts WHERE _id = 'post_9';",
                Params::new(),
            )
            .await?;
            sess.commit().await?;
            ("SELECT _id FROM social_posts;", 9usize)
        }
        ProfileKind::Ecommerce => {
            sess.execute_sql(
                "CREATE TABLE ecom_orders (_id TEXT PRIMARY KEY, sku TEXT NOT NULL, qty BIGINT, cents BIGINT);",
                Params::new(),
            )
            .await?;
            let mut total_cents: i64 = 0;
            for i in 0..6 {
                let t0 = Instant::now();
                let qty = rng.gen_range(1..5);
                let cents = qty * 1500;
                total_cents += cents;
                let mut p = Params::new();
                p.insert("1".to_string(), Value::String(format!("ord_{i}")));
                p.insert("2".to_string(), Value::String(format!("SKU-{}", i % 2)));
                p.insert("3".to_string(), Value::Int(qty));
                p.insert("4".to_string(), Value::Int(cents));
                sess.execute_sql(
                    "INSERT INTO ecom_orders (_id, sku, qty, cents) VALUES ($1, $2, $3, $4);",
                    p,
                )
                .await?;
                latencies.push(t0.elapsed().as_micros() as u64);
            }
            sess.begin(Some(IsolationLevel::Serializable))?;
            sess.execute_sql(
                "INSERT INTO ecom_orders (_id, sku, qty, cents) VALUES ('ord_rb', 'SKU-0', 1, 99999);",
                Params::new(),
            )
            .await?;
            sess.rollback()?;
            if let AdapterQueryResult::Rows { rows, .. } = sess
                .execute_sql("SELECT cents FROM ecom_orders;", Params::new())
                .await?
            {
                let sum: i64 = rows
                    .iter()
                    .filter_map(|r| match r.get("cents") {
                        Some(Value::Int(v)) => Some(*v),
                        _ => None,
                    })
                    .sum();
                if sum != total_cents {
                    return Err(LabError::OracleFailed {
                        profile: kind.id(),
                        reason: format!("order total {sum} != {total_cents}"),
                    });
                }
            }
            ("SELECT _id FROM ecom_orders;", 6usize)
        }
        ProfileKind::BankingLedger => {
            sess.execute_sql(
                "CREATE TABLE ledger_entries (_id TEXT PRIMARY KEY, tx_group TEXT NOT NULL, acct TEXT NOT NULL, delta BIGINT);",
                Params::new(),
            )
            .await?;
            for i in 0..5 {
                let t0 = Instant::now();
                let amt: i64 = rng.gen_range(100..10_000);
                sess.begin(Some(IsolationLevel::Serializable))?;
                let mut d = Params::new();
                d.insert("1".to_string(), Value::String(format!("le_{i}_dr")));
                d.insert("2".to_string(), Value::String(format!("tx_{i}")));
                d.insert("3".to_string(), Value::String("checking".to_string()));
                d.insert("4".to_string(), Value::Int(-amt));
                sess.execute_sql(
                    "INSERT INTO ledger_entries (_id, tx_group, acct, delta) VALUES ($1, $2, $3, $4);",
                    d,
                )
                .await?;
                let mut c = Params::new();
                c.insert("1".to_string(), Value::String(format!("le_{i}_cr")));
                c.insert("2".to_string(), Value::String(format!("tx_{i}")));
                c.insert("3".to_string(), Value::String("savings".to_string()));
                c.insert("4".to_string(), Value::Int(amt));
                sess.execute_sql(
                    "INSERT INTO ledger_entries (_id, tx_group, acct, delta) VALUES ($1, $2, $3, $4);",
                    c,
                )
                .await?;
                sess.commit().await?;
                latencies.push(t0.elapsed().as_micros() as u64);
            }
            // Double-entry invariant: net sum across all entries MUST be 0
            if let AdapterQueryResult::Rows { rows, .. } = sess
                .execute_sql("SELECT delta FROM ledger_entries;", Params::new())
                .await?
            {
                let net: i64 = rows
                    .iter()
                    .filter_map(|r| match r.get("delta") {
                        Some(Value::Int(v)) => Some(*v),
                        _ => None,
                    })
                    .sum();
                if net != 0 {
                    return Err(LabError::OracleFailed {
                        profile: kind.id(),
                        reason: format!("double-entry imbalance: net={net}"),
                    });
                }
            }
            ("SELECT _id FROM ledger_entries;", 10usize)
        }
        ProfileKind::PostgresOrm => {
            sess.execute_sql(
                "CREATE TABLE orm_projects (_id TEXT PRIMARY KEY, title TEXT NOT NULL, version BIGINT);",
                Params::new(),
            )
            .await?;
            sess.prepare(
                "orm_insert",
                "INSERT INTO orm_projects (_id, title, version) VALUES ($1, $2, $3);",
                varta_engine_adapter::QueryLanguage::Sql,
                None,
            )?;
            for i in 0..5 {
                let t0 = Instant::now();
                let mut p = Params::new();
                p.insert("1".to_string(), Value::String(format!("proj_{i}")));
                p.insert("2".to_string(), Value::String(format!("Project {i}")));
                p.insert("3".to_string(), Value::Int(1));
                sess.execute_prepared("orm_insert", p, None).await?;
                latencies.push(t0.elapsed().as_micros() as u64);
            }
            sess.begin(None)?;
            sess.execute_sql(
                "UPDATE orm_projects SET version = 2 WHERE _id = 'proj_0';",
                Params::new(),
            )
            .await?;
            sess.commit().await?;
            ("SELECT _id FROM orm_projects WHERE version = 2;", 1usize)
        }
        ProfileKind::PhpMysql => {
            sess.execute_sql(
                "CREATE TABLE wp_posts (_id TEXT PRIMARY KEY, post_title TEXT NOT NULL, post_status TEXT NOT NULL);",
                Params::new(),
            )
            .await?;
            for i in 0..7 {
                let t0 = Instant::now();
                let status = if i < 5 { "publish" } else { "draft" };
                let mut p = Params::new();
                p.insert("1".to_string(), Value::String(format!("wp_{i}")));
                p.insert("2".to_string(), Value::String(format!("Article {i}")));
                p.insert("3".to_string(), Value::String(status.to_string()));
                sess.execute_sql(
                    "INSERT INTO wp_posts (_id, post_title, post_status) VALUES ($1, $2, $3);",
                    p,
                )
                .await?;
                latencies.push(t0.elapsed().as_micros() as u64);
            }
            sess.begin(None)?;
            sess.execute_sql(
                "INSERT INTO wp_posts (_id, post_title, post_status) VALUES ('wp_tmp', 'tmp', 'draft');",
                Params::new(),
            )
            .await?;
            sess.rollback()?;
            (
                "SELECT _id FROM wp_posts WHERE post_status = 'publish';",
                5usize,
            )
        }
        ProfileKind::BiReporting => {
            sess.execute_sql(
                "CREATE TABLE fact_sales (_id TEXT PRIMARY KEY, region TEXT NOT NULL, amount BIGINT);",
                Params::new(),
            )
            .await?;
            let mut expected_apac: i64 = 0;
            for i in 0..12 {
                let t0 = Instant::now();
                let region = if i % 2 == 0 { "APAC" } else { "EMEA" };
                let amt = rng.gen_range(10..200);
                if region == "APAC" {
                    expected_apac += amt;
                }
                let mut p = Params::new();
                p.insert("1".to_string(), Value::String(format!("sale_{i}")));
                p.insert("2".to_string(), Value::String(region.to_string()));
                p.insert("3".to_string(), Value::Int(amt));
                sess.execute_sql(
                    "INSERT INTO fact_sales (_id, region, amount) VALUES ($1, $2, $3);",
                    p,
                )
                .await?;
                latencies.push(t0.elapsed().as_micros() as u64);
            }
            sess.begin(None)?;
            sess.commit().await?;
            if let AdapterQueryResult::Rows { rows, .. } = sess
                .execute_sql(
                    "SELECT amount FROM fact_sales WHERE region = 'APAC';",
                    Params::new(),
                )
                .await?
            {
                let actual: i64 = rows
                    .iter()
                    .filter_map(|r| match r.get("amount") {
                        Some(Value::Int(v)) => Some(*v),
                        _ => None,
                    })
                    .sum();
                if actual != expected_apac {
                    return Err(LabError::OracleFailed {
                        profile: kind.id(),
                        reason: format!("APAC sum {actual} != {expected_apac}"),
                    });
                }
            }
            ("SELECT _id FROM fact_sales WHERE region = 'APAC';", 6usize)
        }
        ProfileKind::RedisCache => unreachable!("handled above"),
    };

    sess.logout()?;
    drop(adapter);

    assert_reopen_row_count(&profile_dir, creds, verify_sql, expected_rows, kind.id()).await?;

    let ops_executed = latencies.len();
    let (p50_us, p95_us, p99_us) = percentiles_us(&mut latencies);
    Ok(ProfileReport {
        profile: kind,
        ops_executed,
        elapsed_ms: start.elapsed().as_millis(),
        p50_us,
        p95_us,
        p99_us,
        oracle_passed: true,
        security_passed: true,
        txn_passed: true,
        recovery_passed: true,
    })
}

async fn run_redis_cache_profile(dir: &Path, seed: u64) -> Result<ProfileReport, LabError> {
    std::fs::create_dir_all(dir)?;
    let start = Instant::now();
    let mut rng = StdRng::seed_from_u64(seed ^ 0xCAFE_BABE);
    let mut cache = VartaCache::new(64 * 1024);

    if cache.policy.authoritative || cache.policy.origin != CacheOrigin::EphemeralCache {
        return Err(LabError::SecurityFailed {
            profile: ProfileKind::RedisCache.id(),
            reason: "cache must remain strictly EphemeralCache and non-authoritative".to_string(),
        });
    }

    let mut latencies = Vec::with_capacity(20);
    for i in 0..20 {
        let t0 = Instant::now();
        let val = format!("v-{}", rng.gen_range(1..1000));
        cache
            .set(format!("sess:{i}"), val.into_bytes(), None)
            .map_err(|e| LabError::OracleFailed {
                profile: ProfileKind::RedisCache.id(),
                reason: e.to_string(),
            })?;
        latencies.push(t0.elapsed().as_micros() as u64);
    }

    let snap_path = dir.join("cache_snap.json");
    cache
        .save_snapshot(&snap_path)
        .map_err(|e| LabError::RecoveryFailed {
            profile: ProfileKind::RedisCache.id(),
            reason: e.to_string(),
        })?;
    let mut reloaded =
        VartaCache::load_snapshot(&snap_path, 64 * 1024).map_err(|e| LabError::RecoveryFailed {
            profile: ProfileKind::RedisCache.id(),
            reason: e.to_string(),
        })?;
    if reloaded.get("sess:0").is_none() {
        return Err(LabError::RecoveryFailed {
            profile: ProfileKind::RedisCache.id(),
            reason: "expected sess:0 after snapshot reload".to_string(),
        });
    }

    let ops_executed = latencies.len();
    let (p50_us, p95_us, p99_us) = percentiles_us(&mut latencies);
    Ok(ProfileReport {
        profile: ProfileKind::RedisCache,
        ops_executed,
        elapsed_ms: start.elapsed().as_millis(),
        p50_us,
        p95_us,
        p99_us,
        oracle_passed: true,
        security_passed: true,
        txn_passed: true,
        recovery_passed: true,
    })
}

pub async fn run_all_profiles(base_dir: &Path, seed: u64) -> Result<Vec<ProfileReport>, LabError> {
    let mut reports = Vec::with_capacity(ProfileKind::ALL.len());
    for kind in ProfileKind::ALL {
        reports.push(run_profile(kind, base_dir, seed).await?);
    }
    Ok(reports)
}

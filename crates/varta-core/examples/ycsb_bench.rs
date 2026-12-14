//! YCSB-style (Yahoo! Cloud Serving Benchmark) suite for VartaDB covering Core Workloads A-F.
//!
//! Run with:
//! `cargo run --release -p varta-core --example ycsb_bench -- --workload ALL --profile disk --threads 8`

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::json;
use uuid::Uuid;
use varta_core::{DurabilityMode, Engine, EngineConfig, QueryLanguage, Session};
use varta_query::Params;
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::{DiskConfig, GroupCommitConfig};
use varta_types::{ErrorCode, Value};

const ZIPFIAN_CONSTANT: f64 = 0.99;
const MAX_RMW_RETRIES: usize = 8;

/// RAII cleanup guard ensuring isolated benchmark directories are always removed.
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Storage profile for YCSB execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    Disk,
    Memory,
}

impl Profile {
    fn label(self) -> &'static str {
        match self {
            Self::Disk => "disk (XChaCha20-Poly1305 + GroupCommit fsync)",
            Self::Memory => "memory (ephemeral RAM)",
        }
    }
}

/// Core YCSB workload identifiers (Workloads A through F).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkloadId {
    A,
    B,
    C,
    D,
    E,
    F,
}

impl WorkloadId {
    fn code(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::F => "F",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::A => "Update heavy (50% read / 50% update, zipfian)",
            Self::B => "Read mostly (95% read / 5% update, zipfian)",
            Self::C => "Read only (100% read, zipfian)",
            Self::D => "Read latest (95% read / 5% insert, latest)",
            Self::E => "Short ranges (95% scan 1..100 / 5% insert, zipfian)",
            Self::F => "Read-modify-write (50% read / 50% atomic RMW, zipfian)",
        }
    }
}

#[derive(Debug, Clone)]
struct BenchConfig {
    workloads: Vec<WorkloadId>,
    record_count: usize,
    operation_count: usize,
    threads: usize,
    profile: Profile,
    language: QueryLanguage,
    seed: u64,
    field_count: usize,
    field_length: usize,
    warmup_secs: u64,
    duration_secs: u64,
    json_out: Option<PathBuf>,
}

/// Deterministic 64-bit SplitMix64 PRNG (zero external crates).
#[derive(Debug, Clone)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * SCALE
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        (self.next_u64() % (bound as u64)) as usize
    }

    fn next_ascii(&mut self, len: usize) -> String {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            let idx = self.next_usize(ALPHABET.len());
            out.push(ALPHABET[idx] as char);
        }
        out
    }
}

/// Gray et al. / YCSB Zipfian distribution (`theta = 0.99`).
#[derive(Debug, Clone)]
struct ZipfianParams {
    items: u64,
    theta: f64,
    alpha: f64,
    zetan: f64,
    eta: f64,
}

impl ZipfianParams {
    fn new(items: u64, theta: f64) -> Self {
        let items = items.max(1);
        let zetan = Self::zeta_static(0, items, theta, 0.0);
        let zeta2theta = Self::zeta_static(0, 2.min(items), theta, 0.0);
        let alpha = 1.0 / (1.0 - theta);
        let eta = if items <= 1 {
            0.0
        } else {
            (1.0 - (2.0 / (items as f64)).powf(1.0 - theta)) / (1.0 - zeta2theta / zetan)
        };
        Self {
            items,
            theta,
            alpha,
            zetan,
            eta,
        }
    }

    fn zeta_static(st: u64, n: u64, theta: f64, initial_sum: f64) -> f64 {
        let mut sum = initial_sum;
        for i in st..n {
            sum += 1.0 / ((i + 1) as f64).powf(theta);
        }
        sum
    }

    fn extend_to(&mut self, new_items: u64) {
        if new_items <= self.items {
            return;
        }
        self.zetan = Self::zeta_static(self.items, new_items, self.theta, self.zetan);
        self.items = new_items;
        let zeta2theta = Self::zeta_static(0, 2.min(self.items), self.theta, 0.0);
        self.eta = if self.items <= 1 {
            0.0
        } else {
            (1.0 - (2.0 / (self.items as f64)).powf(1.0 - self.theta))
                / (1.0 - zeta2theta / self.zetan)
        };
    }

    fn sample(&self, rng: &mut SplitMix64) -> u64 {
        if self.items <= 1 {
            return 0;
        }
        let u = rng.next_f64();
        let uz = u * self.zetan;
        if uz < 1.0 {
            return 0;
        }
        if uz < 1.0 + 0.5_f64.powf(self.theta) {
            return 1;
        }
        let spread = (self.items as f64) * (self.eta * u - self.eta + 1.0).powf(self.alpha);
        (spread as u64).min(self.items - 1)
    }
}

/// FNV-1a 64-bit hash matching YCSB `ScrambledZipfianGenerator` so hot keys distribute uniformly.
fn fnv_hash64(mut val: u64) -> u64 {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for _ in 0..8 {
        let octet = val & 0xFF;
        val >>= 8;
        hash ^= octet;
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

fn scrambled_zipfian(zipf: &ZipfianParams, item_count: u64, rng: &mut SplitMix64) -> u64 {
    let z = zipf.sample(rng);
    fnv_hash64(z) % item_count.max(1)
}

const MAX_RESERVOIR_SAMPLES: usize = 500_000;

#[derive(Debug, Clone)]
struct OpMetrics {
    count: usize,
    sum_us: u128,
    min_us: u64,
    max_us: u64,
    rng_state: u64,
    latencies_us: Vec<u64>,
}

impl Default for OpMetrics {
    fn default() -> Self {
        Self {
            count: 0,
            sum_us: 0,
            min_us: u64::MAX,
            max_us: 0,
            rng_state: 0x9E37_79B9_7F4A_7C15,
            latencies_us: Vec::new(),
        }
    }
}

impl OpMetrics {
    fn from_vec(latencies_us: Vec<u64>) -> Self {
        let mut m = Self::default();
        for v in latencies_us {
            m.record(v);
        }
        m
    }

    fn next_rand(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn record(&mut self, elapsed_us: u64) {
        self.count += 1;
        self.sum_us += u128::from(elapsed_us);
        self.min_us = self.min_us.min(elapsed_us);
        self.max_us = self.max_us.max(elapsed_us);
        if self.latencies_us.len() < MAX_RESERVOIR_SAMPLES {
            self.latencies_us.push(elapsed_us);
        } else {
            let idx = (self.next_rand() % (self.count as u64)) as usize;
            if idx < MAX_RESERVOIR_SAMPLES {
                self.latencies_us[idx] = elapsed_us;
            }
        }
    }

    fn merge(&mut self, other: Self) {
        if other.count == 0 {
            return;
        }
        self.count += other.count;
        self.sum_us += other.sum_us;
        self.min_us = self.min_us.min(other.min_us);
        self.max_us = self.max_us.max(other.max_us);
        for v in other.latencies_us {
            if self.latencies_us.len() < MAX_RESERVOIR_SAMPLES {
                self.latencies_us.push(v);
            } else {
                let idx = (self.next_rand() % (self.count as u64)) as usize;
                if idx < MAX_RESERVOIR_SAMPLES {
                    self.latencies_us[idx] = v;
                }
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
struct WorkerMetrics {
    reads: OpMetrics,
    updates: OpMetrics,
    inserts: OpMetrics,
    scans: OpMetrics,
    rmws: OpMetrics,
    errors: usize,
    conflict_retries: usize,
}

impl WorkerMetrics {
    fn merge(&mut self, other: Self) {
        self.reads.merge(other.reads);
        self.updates.merge(other.updates);
        self.inserts.merge(other.inserts);
        self.scans.merge(other.scans);
        self.rmws.merge(other.rmws);
        self.errors += other.errors;
        self.conflict_retries += other.conflict_retries;
    }

    fn total_ops(&self) -> usize {
        self.reads.count
            + self.updates.count
            + self.inserts.count
            + self.scans.count
            + self.rmws.count
    }
}

fn format_key(key_num: u64) -> String {
    format!("user{key_num:010}")
}

fn percentile_us(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64) * pct).floor() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn compute_op_summary(name: &str, mut m: OpMetrics) -> Option<serde_json::Value> {
    if m.count == 0 {
        return None;
    }
    m.latencies_us.sort_unstable();
    let count = m.count;
    let avg = (m.sum_us as f64) / (count as f64);
    let min = m.min_us;
    let p50 = percentile_us(&m.latencies_us, 0.50);
    let p95 = percentile_us(&m.latencies_us, 0.95);
    let p99 = percentile_us(&m.latencies_us, 0.99);
    let p999 = percentile_us(&m.latencies_us, 0.999);
    let max = m.max_us;

    println!(
        "[{name}], Operations={count}, AvgLatency(us)={avg:.1}, MinLatency(us)={min}, p50(us)={p50}, p95(us)={p95}, p99(us)={p99}, p99.9(us)={p999}, MaxLatency(us)={max}"
    );

    Some(json!({
        "op": name,
        "operations": count,
        "avg_us": (avg * 10.0).round() / 10.0,
        "min_us": min,
        "p50_us": p50,
        "p95_us": p95,
        "p99_us": p99,
        "p999_us": p999,
        "max_us": max,
    }))
}

fn sample_rss_and_cpu() -> (u64, String) {
    let pid = std::process::id().to_string();
    let Ok(out) = Command::new("ps")
        .args(["-o", "rss=,time=,%cpu=", "-p", &pid])
        .output()
    else {
        return (0, "unknown".to_string());
    };
    if !out.status.success() {
        return (0, "unknown".to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let rss = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let cpu_time = parts.next().unwrap_or("?");
    let cpu_pct = parts.next().unwrap_or("?");
    (rss, format!("time={cpu_time},cpu={cpu_pct}%"))
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += dir_size_bytes(&p);
        } else if let Ok(meta) = entry.metadata() {
            total += meta.len();
        }
    }
    total
}

/// Pre-built parameterized statement templates so workers do zero template string formatting on hot paths.
#[derive(Debug, Clone)]
struct StmtTemplates {
    language: QueryLanguage,
    insert: String,
    read: String,
    update: String,
}

impl StmtTemplates {
    fn new(language: QueryLanguage, field_count: usize) -> Self {
        match language {
            QueryLanguage::VartaQl => {
                let mut doc_fields = String::from(r#""_id": $id, "key_num": $key_num"#);
                for f in 0..field_count {
                    doc_fields.push_str(&format!(r#", "field{f}": $field{f}"#));
                }
                Self {
                    language,
                    insert: format!("usertable.insert({{ {doc_fields} }})"),
                    read: "usertable.get($id)".to_string(),
                    update: r#"usertable.where(_id == $id).update({ "field0": $val })"#.to_string(),
                }
            }
            QueryLanguage::Sql => {
                let mut cols = String::from("_id, key_num");
                let mut placeholders = String::from("$1, $2");
                for f in 0..field_count {
                    cols.push_str(&format!(", field{f}"));
                    placeholders.push_str(&format!(", ${}", f + 3));
                }
                Self {
                    language,
                    insert: format!("INSERT INTO usertable ({cols}) VALUES ({placeholders});"),
                    read: "SELECT * FROM usertable WHERE _id = $1;".to_string(),
                    update: "UPDATE usertable SET field0 = $1 WHERE _id = $2;".to_string(),
                }
            }
        }
    }

    fn scan_query(&self, scan_len: usize) -> String {
        match self.language {
            QueryLanguage::VartaQl => {
                format!("usertable.where(key_num >= $start).sort(key_num asc).take({scan_len})")
            }
            QueryLanguage::Sql => {
                format!("SELECT * FROM usertable WHERE key_num >= $1 ORDER BY key_num ASC LIMIT {scan_len};")
            }
        }
    }
}

fn build_insert_params(
    language: QueryLanguage,
    key_num: u64,
    field_count: usize,
    field_length: usize,
    rng: &mut SplitMix64,
) -> Params {
    let mut params = Params::new();
    let id_val = Value::String(format_key(key_num));
    let key_val = Value::Int(key_num as i64);
    match language {
        QueryLanguage::VartaQl => {
            params.insert("id".to_string(), id_val);
            params.insert("key_num".to_string(), key_val);
            for f in 0..field_count {
                params.insert(
                    format!("field{f}"),
                    Value::String(rng.next_ascii(field_length)),
                );
            }
        }
        QueryLanguage::Sql => {
            params.insert("1".to_string(), id_val);
            params.insert("2".to_string(), key_val);
            for f in 0..field_count {
                params.insert(
                    format!("{}", f + 3),
                    Value::String(rng.next_ascii(field_length)),
                );
            }
        }
    }
    params
}

fn build_read_params(language: QueryLanguage, key_num: u64) -> Params {
    let mut params = Params::new();
    let key = match language {
        QueryLanguage::VartaQl => "id",
        QueryLanguage::Sql => "1",
    };
    params.insert(key.to_string(), Value::String(format_key(key_num)));
    params
}

fn build_update_params(language: QueryLanguage, key_num: u64, new_val: String) -> Params {
    let mut params = Params::new();
    match language {
        QueryLanguage::VartaQl => {
            params.insert("id".to_string(), Value::String(format_key(key_num)));
            params.insert("val".to_string(), Value::String(new_val));
        }
        QueryLanguage::Sql => {
            params.insert("1".to_string(), Value::String(new_val));
            params.insert("2".to_string(), Value::String(format_key(key_num)));
        }
    }
    params
}

fn build_scan_params(language: QueryLanguage, start_key: u64) -> Params {
    let mut params = Params::new();
    let key = match language {
        QueryLanguage::VartaQl => "start",
        QueryLanguage::Sql => "1",
    };
    params.insert(key.to_string(), Value::Int(start_key as i64));
    params
}

async fn setup_schema(session: &Session, cfg: &BenchConfig) {
    match cfg.language {
        QueryLanguage::VartaQl => {
            session
                .query_with_language(
                    "create collection usertable",
                    Params::new(),
                    QueryLanguage::VartaQl,
                )
                .await
                .expect("create collection");
            session
                .query_with_language(
                    "create index usertable.key_num",
                    Params::new(),
                    QueryLanguage::VartaQl,
                )
                .await
                .expect("create index");
        }
        QueryLanguage::Sql => {
            let mut cols = String::from("_id TEXT PRIMARY KEY, key_num BIGINT NOT NULL");
            for f in 0..cfg.field_count {
                cols.push_str(&format!(", field{f} TEXT NOT NULL"));
            }
            let ddl = format!("CREATE TABLE usertable ({cols});");
            session
                .query_with_language(&ddl, Params::new(), QueryLanguage::Sql)
                .await
                .expect("create table");
            session
                .query_with_language(
                    "CREATE INDEX usertable_key_num ON usertable (key_num);",
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .expect("create index");
        }
    }
}

async fn run_load_phase(
    session: &Arc<Session>,
    cfg: &BenchConfig,
    templates: &Arc<StmtTemplates>,
) -> (Vec<u64>, f64, usize) {
    let next_key = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(cfg.threads);
    let start = Instant::now();

    for worker_id in 0..cfg.threads {
        let sess = Arc::clone(session);
        let tmpl = Arc::clone(templates);
        let cursor = Arc::clone(&next_key);
        let total = cfg.record_count;
        let field_count = cfg.field_count;
        let field_length = cfg.field_length;
        let seed = cfg.seed ^ (worker_id as u64).wrapping_add(0x1000);

        handles.push(tokio::spawn(async move {
            let mut rng = SplitMix64::new(seed);
            let mut lats = Vec::with_capacity(total / 4 + 16);
            let mut errs = 0usize;
            loop {
                let k = cursor.fetch_add(1, Ordering::Relaxed);
                if k >= total {
                    break;
                }
                let params = build_insert_params(
                    tmpl.language,
                    k as u64,
                    field_count,
                    field_length,
                    &mut rng,
                );
                let t0 = Instant::now();
                match sess
                    .query_with_language(&tmpl.insert, params, tmpl.language)
                    .await
                {
                    Ok(_) => lats.push(t0.elapsed().as_micros() as u64),
                    Err(_) => errs += 1,
                }
            }
            (lats, errs)
        }));
    }

    let mut all_lats = Vec::with_capacity(cfg.record_count);
    let mut total_errs = 0usize;
    for h in handles {
        let (lats, errs) = h.await.expect("load worker join");
        all_lats.extend(lats);
        total_errs += errs;
    }
    (all_lats, start.elapsed().as_secs_f64(), total_errs)
}

async fn execute_update_retry(
    session: &Session,
    tmpl: &StmtTemplates,
    key_num: u64,
    new_val: String,
) -> (bool, usize) {
    let mut retries = 0usize;
    loop {
        let params = build_update_params(tmpl.language, key_num, new_val.clone());
        match session
            .query_with_language(&tmpl.update, params, tmpl.language)
            .await
        {
            Ok(_) => return (true, retries),
            Err(err) if err.code == ErrorCode::Conflict && retries < MAX_RMW_RETRIES => {
                retries += 1;
            }
            Err(_) => return (false, retries),
        }
    }
}

async fn execute_rmw(
    session: &Session,
    tmpl: &StmtTemplates,
    key_num: u64,
    new_val: String,
) -> (bool, usize) {
    let mut retries = 0usize;
    loop {
        let Ok(mut tx) = session.begin().await else {
            return (false, retries);
        };
        let r_params = build_read_params(tmpl.language, key_num);
        if let Err(err) = tx
            .query_with_language(&tmpl.read, r_params, tmpl.language)
            .await
        {
            if err.code == ErrorCode::Conflict && retries < MAX_RMW_RETRIES {
                retries += 1;
                tx.rollback();
                continue;
            }
            tx.rollback();
            return (false, retries);
        }
        let u_params = build_update_params(tmpl.language, key_num, new_val.clone());
        if let Err(err) = tx
            .query_with_language(&tmpl.update, u_params, tmpl.language)
            .await
        {
            if err.code == ErrorCode::Conflict && retries < MAX_RMW_RETRIES {
                retries += 1;
                tx.rollback();
                continue;
            }
            tx.rollback();
            return (false, retries);
        }
        match tx.commit().await {
            Ok(_) => return (true, retries),
            Err(err) if err.code == ErrorCode::Conflict && retries < MAX_RMW_RETRIES => {
                retries += 1;
            }
            Err(_) => return (false, retries),
        }
    }
}

async fn run_workload_once(workload: WorkloadId, cfg: &BenchConfig) -> serde_json::Value {
    let dir = env::temp_dir().join(format!("varta_ycsb_{}_{}", workload.code(), Uuid::new_v4()));
    let _dir_guard = if cfg.profile == Profile::Disk {
        fs::create_dir_all(&dir).expect("mkdir ycsb");
        Some(TempDirGuard(dir.clone()))
    } else {
        None
    };

    let durability = match cfg.profile {
        Profile::Disk => DurabilityMode::Disk {
            data_dir: dir.clone(),
            disk_config: DiskConfig {
                encryption_key: Some(EncryptionKey::generate()),
                group_commit: Some(GroupCommitConfig::default()),
                ..DiskConfig::default()
            },
        },
        Profile::Memory => DurabilityMode::Memory,
    };

    let engine = Arc::new(
        Engine::open(EngineConfig {
            durability,
            ..EngineConfig::default()
        })
        .await
        .expect("open engine"),
    );
    let pw = SecretString::new("YcsbBench!2026".to_string());
    engine.bootstrap_owner("ycsb", &pw).expect("bootstrap");
    let session = Arc::new(
        engine
            .authenticate(Credentials {
                username: "ycsb".to_string(),
                password: pw,
            })
            .await
            .expect("auth"),
    );

    setup_schema(&session, cfg).await;
    let templates = Arc::new(StmtTemplates::new(cfg.language, cfg.field_count));

    println!("\n============================================================");
    println!(
        "YCSB Workload {} — {}",
        workload.code(),
        workload.description()
    );
    println!(
        "Profile: {} | Language: {:?} | Threads: {} | Seed: {} | Records: {} | Ops: {} | Fields: {}x{}B",
        cfg.profile.label(),
        cfg.language,
        cfg.threads,
        cfg.seed,
        cfg.record_count,
        cfg.operation_count,
        cfg.field_count,
        cfg.field_length
    );

    // 1. LOAD phase
    let (load_lats, load_secs, load_errs) = run_load_phase(&session, cfg, &templates).await;
    let load_ops_s = (load_lats.len() as f64) / load_secs.max(1e-6);
    println!(
        "[LOAD_OVERALL], RunTime(ms)={:.1}, Throughput(ops/sec)={load_ops_s:.1}, Errors={load_errs}",
        load_secs * 1000.0
    );
    let load_summary = compute_op_summary("LOAD", OpMetrics::from_vec(load_lats));

    // 2. RUN phase
    let zipf_base = ZipfianParams::new(cfg.record_count as u64, ZIPFIAN_CONSTANT);
    let latest_zipf = Arc::new(Mutex::new(ZipfianParams::new(
        (cfg.record_count as u64).max(1),
        ZIPFIAN_CONSTANT,
    )));
    let next_insert_key = Arc::new(AtomicU64::new(cfg.record_count as u64));
    let next_op_idx = Arc::new(AtomicUsize::new(0));
    let total_op_budget = cfg.operation_count;

    let run_start = Instant::now();
    let warmup_end = (cfg.duration_secs > 0 && cfg.warmup_secs > 0)
        .then(|| run_start + std::time::Duration::from_secs(cfg.warmup_secs));
    let measure_end = (cfg.duration_secs > 0)
        .then(|| run_start + std::time::Duration::from_secs(cfg.warmup_secs + cfg.duration_secs));
    let gc_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gc_handle = if cfg.duration_secs > 0 {
        let eng_gc = Arc::clone(&engine);
        let stop_flag = Arc::clone(&gc_stop);
        Some(tokio::spawn(async move {
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let _ = eng_gc.gc_versions();
            }
        }))
    } else {
        None
    };

    let mut handles = Vec::with_capacity(cfg.threads);
    for worker_id in 0..cfg.threads {
        let sess = Arc::clone(&session);
        let tmpl = Arc::clone(&templates);
        let z_base = zipf_base.clone();
        let l_zipf = Arc::clone(&latest_zipf);
        let ins_counter = Arc::clone(&next_insert_key);
        let op_cursor = Arc::clone(&next_op_idx);
        let record_count = cfg.record_count as u64;
        let field_count = cfg.field_count;
        let field_length = cfg.field_length;
        let seed = cfg.seed ^ ((worker_id as u64 + 1) * 0x517C_C1B7_2722_0A95);

        handles.push(tokio::spawn(async move {
            let mut rng = SplitMix64::new(seed);
            let mut wm = WorkerMetrics::default();

            loop {
                if let Some(end_at) = measure_end {
                    if Instant::now() >= end_at {
                        break;
                    }
                } else if op_cursor.fetch_add(1, Ordering::Relaxed) >= total_op_budget {
                    break;
                }
                let in_window = warmup_end.is_none_or(|w| Instant::now() >= w);
                let mut sink = WorkerMetrics::default();
                let target_wm = if in_window { &mut wm } else { &mut sink };

                let choice = rng.next_usize(100);
                match workload {
                    WorkloadId::A | WorkloadId::B | WorkloadId::C => {
                        let is_read = match workload {
                            WorkloadId::A => choice < 50,
                            WorkloadId::B => choice < 95,
                            WorkloadId::C => true,
                            _ => unreachable!(),
                        };
                        let key_num = scrambled_zipfian(&z_base, record_count, &mut rng);
                        let t0 = Instant::now();
                        if is_read {
                            let params = build_read_params(tmpl.language, key_num);
                            match sess
                                .query_with_language(&tmpl.read, params, tmpl.language)
                                .await
                            {
                                Ok(_) => target_wm.reads.record(t0.elapsed().as_micros() as u64),
                                Err(_) => target_wm.errors += 1,
                            }
                        } else {
                            let new_val = rng.next_ascii(field_length);
                            let t0 = Instant::now();
                            let (ok, retries) =
                                execute_update_retry(&sess, &tmpl, key_num, new_val).await;
                            target_wm.conflict_retries += retries;
                            if ok {
                                target_wm.updates.record(t0.elapsed().as_micros() as u64);
                            } else {
                                target_wm.errors += 1;
                            }
                        }
                    }
                    WorkloadId::D => {
                        if choice < 95 {
                            // Latest distribution favors recently inserted keys.
                            let max_k = ins_counter.load(Ordering::Acquire).max(1);
                            let offset = {
                                let mut guard = l_zipf.lock().unwrap();
                                guard.extend_to(max_k);
                                guard.sample(&mut rng)
                            };
                            let key_num = (max_k - 1).saturating_sub(offset);
                            let params = build_read_params(tmpl.language, key_num);
                            let t0 = Instant::now();
                            match sess
                                .query_with_language(&tmpl.read, params, tmpl.language)
                                .await
                            {
                                Ok(_) => wm.reads.record(t0.elapsed().as_micros() as u64),
                                Err(_) => wm.errors += 1,
                            }
                        } else {
                            let key_num = ins_counter.fetch_add(1, Ordering::AcqRel);
                            let params = build_insert_params(
                                tmpl.language,
                                key_num,
                                field_count,
                                field_length,
                                &mut rng,
                            );
                            let t0 = Instant::now();
                            match sess
                                .query_with_language(&tmpl.insert, params, tmpl.language)
                                .await
                            {
                                Ok(_) => wm.inserts.record(t0.elapsed().as_micros() as u64),
                                Err(_) => wm.errors += 1,
                            }
                        }
                    }
                    WorkloadId::E => {
                        if choice < 95 {
                            let cur_max = ins_counter.load(Ordering::Acquire).max(1);
                            let start_key = scrambled_zipfian(&z_base, cur_max, &mut rng);
                            let scan_len = 1 + rng.next_usize(100);
                            let sql_or_vql = tmpl.scan_query(scan_len);
                            let params = build_scan_params(tmpl.language, start_key);
                            let t0 = Instant::now();
                            match sess
                                .query_with_language(&sql_or_vql, params, tmpl.language)
                                .await
                            {
                                Ok(_) => wm.scans.record(t0.elapsed().as_micros() as u64),
                                Err(_) => wm.errors += 1,
                            }
                        } else {
                            let key_num = ins_counter.fetch_add(1, Ordering::AcqRel);
                            let params = build_insert_params(
                                tmpl.language,
                                key_num,
                                field_count,
                                field_length,
                                &mut rng,
                            );
                            let t0 = Instant::now();
                            match sess
                                .query_with_language(&tmpl.insert, params, tmpl.language)
                                .await
                            {
                                Ok(_) => wm.inserts.record(t0.elapsed().as_micros() as u64),
                                Err(_) => wm.errors += 1,
                            }
                        }
                    }
                    WorkloadId::F => {
                        let key_num = scrambled_zipfian(&z_base, record_count, &mut rng);
                        if choice < 50 {
                            let params = build_read_params(tmpl.language, key_num);
                            let t0 = Instant::now();
                            match sess
                                .query_with_language(&tmpl.read, params, tmpl.language)
                                .await
                            {
                                Ok(_) => wm.reads.record(t0.elapsed().as_micros() as u64),
                                Err(_) => wm.errors += 1,
                            }
                        } else {
                            let new_val = rng.next_ascii(field_length);
                            let t0 = Instant::now();
                            let (ok, retries) = execute_rmw(&sess, &tmpl, key_num, new_val).await;
                            wm.conflict_retries += retries;
                            if ok {
                                wm.rmws.record(t0.elapsed().as_micros() as u64);
                            } else {
                                wm.errors += 1;
                            }
                        }
                    }
                }
            }
            wm
        }));
    }

    let mut total = WorkerMetrics::default();
    for h in handles {
        total.merge(h.await.expect("run worker join"));
    }
    gc_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(h) = gc_handle {
        let _ = h.await;
    }
    let run_secs = match warmup_end {
        Some(w) => Instant::now().saturating_duration_since(w).as_secs_f64(),
        None => run_start.elapsed().as_secs_f64(),
    };
    let total_ops = total.total_ops();
    let throughput = (total_ops as f64) / run_secs.max(1e-6);
    let (rss_kib, cpu_info) = sample_rss_and_cpu();
    let disk_kib = if cfg.profile == Profile::Disk {
        dir_size_bytes(&dir) / 1024
    } else {
        0
    };

    println!(
        "[OVERALL], RunTime(ms)={:.1}, Throughput(ops/sec)={throughput:.1}, RSS(KiB)={rss_kib}, CPU=({cpu_info}), Disk(KiB)={disk_kib}, Errors={}, ConflictRetries={}",
        run_secs * 1000.0,
        total.errors,
        total.conflict_retries
    );

    let mut ops_json = Vec::new();
    if let Some(v) = load_summary {
        ops_json.push(v);
    }
    for (label, m) in [
        ("READ", total.reads),
        ("UPDATE", total.updates),
        ("INSERT", total.inserts),
        ("SCAN", total.scans),
        ("READ-MODIFY-WRITE", total.rmws),
    ] {
        if let Some(v) = compute_op_summary(label, m) {
            ops_json.push(v);
        }
    }

    engine.shutdown();

    json!({
        "workload": workload.code(),
        "description": workload.description(),
        "profile": match cfg.profile { Profile::Disk => "disk", Profile::Memory => "memory" },
        "language": match cfg.language { QueryLanguage::VartaQl => "vartaql", QueryLanguage::Sql => "sql" },
        "record_count": cfg.record_count,
        "operation_count": cfg.operation_count,
        "threads": cfg.threads,
        "seed": cfg.seed,
        "load_runtime_ms": (load_secs * 1000.0 * 10.0).round() / 10.0,
        "load_throughput_ops_sec": (load_ops_s * 10.0).round() / 10.0,
        "run_runtime_ms": (run_secs * 1000.0 * 10.0).round() / 10.0,
        "run_throughput_ops_sec": (throughput * 10.0).round() / 10.0,
        "rss_kib": rss_kib,
        "disk_kib": disk_kib,
        "errors": total.errors,
        "conflict_retries": total.conflict_retries,
        "operations": ops_json,
    })
}

fn parse_workloads(raw: &str) -> Vec<WorkloadId> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "A" => vec![WorkloadId::A],
        "B" => vec![WorkloadId::B],
        "C" => vec![WorkloadId::C],
        "D" => vec![WorkloadId::D],
        "E" => vec![WorkloadId::E],
        "F" => vec![WorkloadId::F],
        "ALL" => vec![
            WorkloadId::A,
            WorkloadId::B,
            WorkloadId::C,
            WorkloadId::D,
            WorkloadId::E,
            WorkloadId::F,
        ],
        other => {
            eprintln!("unsupported --workload '{other}' (use A|B|C|D|E|F|ALL)");
            std::process::exit(2);
        }
    }
}

fn parse_args() -> BenchConfig {
    let mut cfg = BenchConfig {
        workloads: parse_workloads("ALL"),
        record_count: 10_000,
        operation_count: 10_000,
        threads: 8,
        profile: Profile::Disk,
        language: QueryLanguage::VartaQl,
        seed: 42,
        field_count: 10,
        field_length: 100,
        warmup_secs: 0,
        duration_secs: 0,
        json_out: None,
    };

    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        let next_val = |name: &str, iter: &mut std::iter::Skip<env::Args>| -> String {
            iter.next().unwrap_or_else(|| {
                eprintln!("missing value for {name}");
                std::process::exit(2);
            })
        };
        match flag.as_str() {
            "--workload" => cfg.workloads = parse_workloads(&next_val("--workload", &mut args)),
            "--recordcount" => {
                cfg.record_count = next_val("--recordcount", &mut args).parse().unwrap()
            }
            "--operationcount" => {
                cfg.operation_count = next_val("--operationcount", &mut args).parse().unwrap();
            }
            "--threads" => cfg.threads = next_val("--threads", &mut args).parse().unwrap(),
            "--profile" => match next_val("--profile", &mut args)
                .to_ascii_lowercase()
                .as_str()
            {
                "disk" => cfg.profile = Profile::Disk,
                "memory" => cfg.profile = Profile::Memory,
                other => {
                    eprintln!("unsupported --profile '{other}' (use disk|memory)");
                    std::process::exit(2);
                }
            },
            "--language" => {
                match next_val("--language", &mut args)
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "vartaql" => cfg.language = QueryLanguage::VartaQl,
                    "sql" => cfg.language = QueryLanguage::Sql,
                    other => {
                        eprintln!("unsupported --language '{other}' (use vartaql|sql)");
                        std::process::exit(2);
                    }
                }
            }
            "--seed" => cfg.seed = next_val("--seed", &mut args).parse().unwrap(),
            "--fieldcount" => {
                cfg.field_count = next_val("--fieldcount", &mut args).parse().unwrap()
            }
            "--fieldlength" => {
                cfg.field_length = next_val("--fieldlength", &mut args).parse().unwrap();
            }
            "--warmup-secs" => {
                cfg.warmup_secs = next_val("--warmup-secs", &mut args).parse().unwrap();
            }
            "--duration-secs" => {
                cfg.duration_secs = next_val("--duration-secs", &mut args).parse().unwrap();
            }
            "--json-out" => cfg.json_out = Some(PathBuf::from(next_val("--json-out", &mut args))),
            "--help" | "-h" => {
                println!(
                    "Usage: ycsb_bench [--workload A|B|C|D|E|F|ALL] [--recordcount N] [--operationcount N] [--threads N] [--profile disk|memory] [--language vartaql|sql] [--seed N] [--fieldcount N] [--fieldlength N] [--json-out PATH]"
                );
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown flag '{other}'; pass --help for usage");
                std::process::exit(2);
            }
        }
    }
    cfg
}

#[tokio::main]
async fn main() {
    let cfg = parse_args();
    println!(
        "VartaDB YCSB Benchmark Harness | os={} arch={}",
        env::consts::OS,
        env::consts::ARCH
    );

    let mut results = Vec::with_capacity(cfg.workloads.len());
    for &wl in &cfg.workloads {
        results.push(run_workload_once(wl, &cfg).await);
    }

    if let Some(ref path) = cfg.json_out {
        let payload = json!({
            "os": env::consts::OS,
            "arch": env::consts::ARCH,
            "results": results,
        });
        fs::write(path, serde_json::to_string_pretty(&payload).unwrap()).expect("write json");
        println!("\nSaved JSON metrics to {}", path.display());
    }
}

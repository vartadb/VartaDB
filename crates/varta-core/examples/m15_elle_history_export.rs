//! Official Elle History Exporter (`list-append` model, `IsolationLevel::Serializable`).
//! Emits a Jepsen/Elle EDN history file for `elle.list-append/check`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use varta_core::{Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, SecretString};
use varta_types::{ErrorCode, Value};

#[derive(Clone)]
enum OpType {
    Invoke,
    Ok,
    Fail,
}

impl OpType {
    fn as_edn(&self) -> &'static str {
        match self {
            Self::Invoke => ":invoke",
            Self::Ok => ":ok",
            Self::Fail => ":fail",
        }
    }
}

#[derive(Clone)]
struct HistoryEvent {
    index: usize,
    op_type: OpType,
    process: usize,
    value_edn: String,
    error_edn: Option<&'static str>,
}

fn parse_list(raw: &str) -> Vec<i64> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<i64>().unwrap())
        .collect()
}

fn format_edn_vec(vals: &[i64]) -> String {
    let joined = vals
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    format!("[{joined}]")
}

#[tokio::main]
async fn main() {
    let out_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/varta_elle_history.edn".to_string());
    let seed: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let num_keys = 5i64;
    let txns_per_worker = 80usize;

    let engine = Arc::new(Engine::open(EngineConfig::default()).await.unwrap());
    let pass = SecretString::new("EllePass#2026!");
    engine.bootstrap_owner("owner", &pass).unwrap();
    let sess = engine
        .authenticate(Credentials {
            username: "owner".to_string(),
            password: pass.clone(),
        })
        .await
        .unwrap();

    sess.query_with_language(
        "CREATE TABLE elle_kv (k BIGINT PRIMARY KEY, v TEXT NOT NULL);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await
    .unwrap();
    for k in 0..num_keys {
        sess.query_with_language(
            &format!("INSERT INTO elle_kv (k, v) VALUES ({k}, '');"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    }

    let next_val = Arc::new(AtomicU64::new(1));
    let history = Arc::new(Mutex::new(Vec::<HistoryEvent>::new()));

    let mut handles = Vec::new();
    for proc_id in 0..4usize {
        let eng = Arc::clone(&engine);
        let p = pass.clone();
        let nv = Arc::clone(&next_val);
        let hist = Arc::clone(&history);
        handles.push(tokio::spawn(async move {
            let s = eng
                .authenticate(Credentials {
                    username: "owner".to_string(),
                    password: p,
                })
                .await
                .unwrap();
            for step in 0..txns_per_worker {
                let k_read = ((proc_id * 3 + step + seed) as i64) % num_keys;
                let k_write = ((proc_id * 3 + step + seed + 1) as i64) % num_keys;
                let append_val = nv.fetch_add(1, Ordering::SeqCst) as i64;

                let invoke_edn = format!("[[:r {k_read} nil] [:append {k_write} {append_val}]]");
                {
                    let mut g = hist.lock().unwrap();
                    let idx = g.len();
                    g.push(HistoryEvent {
                        index: idx,
                        op_type: OpType::Invoke,
                        process: proc_id,
                        value_edn: invoke_edn.clone(),
                        error_edn: None,
                    });
                }

                let mut tx = s
                    .begin_with_isolation(IsolationLevel::Serializable)
                    .await
                    .unwrap();

                let r1 = tx
                    .query_with_language(
                        &format!("SELECT v FROM elle_kv WHERE k = {k_read};"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                let r_list = match r1 {
                    QueryOutput::Rows { chunks, .. } => {
                        match chunks
                            .into_iter()
                            .flatten()
                            .next()
                            .unwrap()
                            .get("v")
                            .unwrap()
                        {
                            Value::String(s) => parse_list(s),
                            _ => Vec::new(),
                        }
                    }
                    _ => Vec::new(),
                };

                let r2 = tx
                    .query_with_language(
                        &format!("SELECT v FROM elle_kv WHERE k = {k_write};"),
                        Params::new(),
                        QueryLanguage::Sql,
                    )
                    .await
                    .unwrap();
                let mut w_list = match r2 {
                    QueryOutput::Rows { chunks, .. } => {
                        match chunks
                            .into_iter()
                            .flatten()
                            .next()
                            .unwrap()
                            .get("v")
                            .unwrap()
                        {
                            Value::String(s) => parse_list(s),
                            _ => Vec::new(),
                        }
                    }
                    _ => Vec::new(),
                };
                w_list.push(append_val);
                let new_str = w_list
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(",");

                tx.query_with_language(
                    &format!("UPDATE elle_kv SET v = '{new_str}' WHERE k = {k_write};"),
                    Params::new(),
                    QueryLanguage::Sql,
                )
                .await
                .unwrap();

                match tx.commit().await {
                    Ok(_) => {
                        let ok_edn = format!(
                            "[[:r {k_read} {}] [:append {k_write} {append_val}]]",
                            format_edn_vec(&r_list)
                        );
                        let mut g = hist.lock().unwrap();
                        let idx = g.len();
                        g.push(HistoryEvent {
                            index: idx,
                            op_type: OpType::Ok,
                            process: proc_id,
                            value_edn: ok_edn,
                            error_edn: None,
                        });
                    }
                    Err(e) if e.code == ErrorCode::Conflict => {
                        let mut g = hist.lock().unwrap();
                        let idx = g.len();
                        g.push(HistoryEvent {
                            index: idx,
                            op_type: OpType::Fail,
                            process: proc_id,
                            value_edn: invoke_edn,
                            error_edn: Some(":conflict"),
                        });
                    }
                    Err(e) => panic!("unexpected commit error: {e}"),
                }
            }
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    let g = history.lock().unwrap();
    let mut f = std::fs::File::create(&out_path).unwrap();
    writeln!(f, "[").unwrap();
    for ev in g.iter() {
        if let Some(err) = ev.error_edn {
            writeln!(
                f,
                "  {{:index {}, :type {}, :process {}, :value {}, :error {}}}",
                ev.index,
                ev.op_type.as_edn(),
                ev.process,
                ev.value_edn,
                err
            )
            .unwrap();
        } else {
            writeln!(
                f,
                "  {{:index {}, :type {}, :process {}, :value {}}}",
                ev.index,
                ev.op_type.as_edn(),
                ev.process,
                ev.value_edn
            )
            .unwrap();
        }
    }
    writeln!(f, "]").unwrap();
    println!("ELLE_HISTORY_EXPORTED path={out_path} events={}", g.len());
}

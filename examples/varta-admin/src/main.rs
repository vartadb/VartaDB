//! phpMyAdmin-style web console sample application for VartaDB (`varta-admin`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value as JsonValue};
use varta_catalog::Catalog;
use varta_core::{CdcOp, DurabilityMode, Engine, EngineConfig, Session};
use varta_protocol::{decode_params, encode_row};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{Limits, VartaError};

#[derive(Debug, Parser)]
#[command(
    name = "varta-admin",
    about = "phpMyAdmin-style web console for VartaDB"
)]
struct Args {
    /// HTTP listen address (e.g. 127.0.0.1:8090)
    #[arg(long, default_value = "127.0.0.1:8090")]
    bind: SocketAddr,

    /// Optional data directory for Disk durability mode (defaults to in-memory)
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Encryption key file (required when --data-dir is set)
    #[arg(long)]
    key_file: Option<PathBuf>,

    /// Disable automatic demo dataset seeding on startup
    #[arg(long, default_value_t = false)]
    no_seed: bool,
}

#[derive(Debug, Clone)]
struct AppState {
    engine: Engine,
    session: Session,
    mode_label: String,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }

    fn from_varta(err: VartaError) -> Self {
        let status = match err.code {
            varta_types::ErrorCode::InvalidQuery | varta_types::ErrorCode::TypeError => {
                StatusCode::BAD_REQUEST
            }
            varta_types::ErrorCode::NotFound => StatusCode::NOT_FOUND,
            varta_types::ErrorCode::AlreadyExists | varta_types::ErrorCode::Conflict => {
                StatusCode::CONFLICT
            }
            varta_types::ErrorCode::Unauthenticated => StatusCode::UNAUTHORIZED,
            varta_types::ErrorCode::Forbidden => StatusCode::FORBIDDEN,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self {
            status,
            message: err.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

#[derive(Debug, Serialize)]
struct IndexInfo {
    name: String,
    fields: Vec<String>,
    unique: bool,
    online: bool,
}

#[derive(Debug, Serialize)]
struct CollectionInfo {
    name: String,
    row_count: usize,
    indexes: Vec<IndexInfo>,
}

#[derive(Debug, Serialize)]
struct MetricsDto {
    active_snapshots: usize,
    latest_commit_seq: u64,
    write_disabled: bool,
    shutting_down: bool,
}

#[derive(Debug, Serialize)]
struct InfoResponse {
    mode: String,
    metrics: MetricsDto,
    collections: Vec<CollectionInfo>,
}

#[derive(Debug, Deserialize)]
struct BrowseQuery {
    limit: Option<usize>,
    offset: Option<usize>,
    #[serde(rename = "where")]
    where_clause: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateCollectionReq {
    name: String,
}

#[derive(Debug, Deserialize)]
struct CreateIndexReq {
    field: String,
}

#[derive(Debug, Deserialize)]
struct InsertRowReq {
    doc: Map<String, JsonValue>,
}

#[derive(Debug, Deserialize)]
struct UpdateRowReq {
    id: JsonValue,
    patch: Map<String, JsonValue>,
}

#[derive(Debug, Deserialize)]
struct DeleteRowReq {
    id: JsonValue,
}

#[derive(Debug, Deserialize)]
struct QueryReq {
    vql: String,
    #[serde(default)]
    params: BTreeMap<String, JsonValue>,
}

#[derive(Debug, Deserialize)]
struct CdcQuery {
    after_seq: Option<u64>,
    limit: Option<usize>,
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(serve_ui))
        .route("/api/info", get(get_info))
        .route("/api/collections", post(create_collection))
        .route(
            "/api/collections/{name}/rows",
            get(browse_rows).post(insert_row),
        )
        .route("/api/collections/{name}/rows/update", post(update_row))
        .route("/api/collections/{name}/rows/delete", post(delete_row))
        .route("/api/collections/{name}/indexes", post(create_index))
        .route("/api/query", post(execute_vql))
        .route("/api/cdc", get(get_cdc))
        .route("/api/checkpoint", post(run_checkpoint))
        .route("/api/seed", post(seed_endpoint))
        .with_state(state)
}

async fn serve_ui() -> Html<&'static str> {
    Html(include_str!("ui.html"))
}

fn flatten_rows(
    output: QueryOutput,
) -> Result<(Vec<BTreeMap<String, JsonValue>>, usize), ApiError> {
    match output {
        QueryOutput::Rows { chunks, total_rows } => {
            let mut rows = Vec::with_capacity(total_rows);
            for chunk in chunks {
                for row in chunk {
                    rows.push(encode_row(&row));
                }
            }
            Ok((rows, total_rows))
        }
        _ => Err(ApiError::bad_request("expected row query output")),
    }
}

async fn count_collection_rows(session: &Session, name: &str) -> Result<usize, ApiError> {
    let vql = format!("{name}.aggregate(cnt = count())");
    let out = session
        .query(&vql, Params::new())
        .await
        .map_err(ApiError::from_varta)?;
    let (rows, _) = flatten_rows(out)?;
    let count = rows
        .first()
        .and_then(|r| r.get("cnt"))
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

async fn get_info(State(state): State<AppState>) -> Result<Json<InfoResponse>, ApiError> {
    let catalog = state
        .engine
        .catalog_snapshot()
        .map_err(ApiError::from_varta)?;
    let metrics = state.engine.metrics();
    let mut collections = Vec::new();
    for name in catalog.list_collections() {
        let def = catalog.get_collection(name).map_err(ApiError::from_varta)?;
        let row_count = count_collection_rows(&state.session, name).await?;
        let indexes = def
            .indexes
            .iter()
            .map(|(ix_name, ix)| IndexInfo {
                name: ix_name.clone(),
                fields: ix.index_fields().into_iter().map(str::to_string).collect(),
                unique: ix.unique,
                online: ix.online_ready,
            })
            .collect();
        collections.push(CollectionInfo {
            name: name.to_string(),
            row_count,
            indexes,
        });
    }

    Ok(Json(InfoResponse {
        mode: state.mode_label,
        metrics: MetricsDto {
            active_snapshots: metrics.active_snapshots,
            latest_commit_seq: metrics.latest_commit_seq,
            write_disabled: metrics.write_disabled,
            shutting_down: metrics.shutting_down,
        },
        collections,
    }))
}

async fn browse_rows(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<BrowseQuery>,
) -> Result<Json<JsonValue>, ApiError> {
    Catalog::validate_identifier(&name, &Limits::default()).map_err(ApiError::from_varta)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let offset = q.offset.unwrap_or(0);

    let mut vql = name.clone();
    if let Some(where_clause) = q.where_clause.as_deref().map(str::trim) {
        if !where_clause.is_empty() {
            vql.push_str(&format!(".where({where_clause})"));
        }
    }
    vql.push_str(".sort(id asc)");

    let started = Instant::now();
    let out = state
        .session
        .query(&vql, Params::new())
        .await
        .map_err(ApiError::from_varta)?;
    let elapsed_ms = started.elapsed().as_millis();
    let (all_rows, total) = flatten_rows(out)?;
    let page_rows: Vec<_> = all_rows.into_iter().skip(offset).take(limit).collect();

    Ok(Json(json!({
        "rows": page_rows,
        "total": total,
        "limit": limit,
        "offset": offset,
        "elapsed_ms": elapsed_ms,
    })))
}

async fn create_collection(
    State(state): State<AppState>,
    Json(req): Json<CreateCollectionReq>,
) -> Result<Json<JsonValue>, ApiError> {
    let name = req.name.trim();
    Catalog::validate_identifier(name, &Limits::default()).map_err(ApiError::from_varta)?;
    let vql = format!("create collection {name}");
    state
        .session
        .query(&vql, Params::new())
        .await
        .map_err(ApiError::from_varta)?;
    Ok(Json(json!({ "created": name })))
}

async fn create_index(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<CreateIndexReq>,
) -> Result<Json<JsonValue>, ApiError> {
    Catalog::validate_identifier(&name, &Limits::default()).map_err(ApiError::from_varta)?;
    let field = req.field.trim();
    Catalog::validate_identifier(field, &Limits::default()).map_err(ApiError::from_varta)?;
    let vql = format!("create index {name}.{field}");
    state
        .session
        .query(&vql, Params::new())
        .await
        .map_err(ApiError::from_varta)?;
    Ok(Json(json!({ "collection": name, "field": field })))
}

fn build_param_object(
    obj: &Map<String, JsonValue>,
    prefix: &str,
    skip_id: bool,
) -> Result<(String, Params), ApiError> {
    let mut raw_params = BTreeMap::new();
    let mut parts = Vec::new();
    for (idx, (k, v)) in obj.iter().enumerate() {
        if skip_id && k == "id" {
            continue;
        }
        let param_name = format!("{prefix}{idx}");
        let encoded_key = serde_json::to_string(k)
            .map_err(|e| ApiError::bad_request(format!("invalid field name '{k}': {e}")))?;
        parts.push(format!("{encoded_key}: ${param_name}"));
        raw_params.insert(param_name, v.clone());
    }
    if parts.is_empty() {
        return Err(ApiError::bad_request(
            "document/patch object cannot be empty",
        ));
    }
    let params = decode_params(&raw_params, &Limits::default()).map_err(ApiError::from_varta)?;
    Ok((format!("{{ {} }}", parts.join(", ")), params))
}

async fn insert_row(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<InsertRowReq>,
) -> Result<Json<JsonValue>, ApiError> {
    Catalog::validate_identifier(&name, &Limits::default()).map_err(ApiError::from_varta)?;
    let (obj_vql, params) = build_param_object(&req.doc, "p", false)?;
    let vql = format!("{name}.insert({obj_vql})");
    let out = state
        .session
        .query(&vql, params)
        .await
        .map_err(ApiError::from_varta)?;
    let affected = match out {
        QueryOutput::Mutated { affected } => affected,
        _ => 0,
    };
    Ok(Json(json!({ "affected": affected })))
}

async fn update_row(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<UpdateRowReq>,
) -> Result<Json<JsonValue>, ApiError> {
    Catalog::validate_identifier(&name, &Limits::default()).map_err(ApiError::from_varta)?;
    let (patch_vql, mut params) = build_param_object(&req.patch, "u", true)?;
    let mut id_map = BTreeMap::new();
    id_map.insert("target_id".to_string(), req.id);
    let id_params = decode_params(&id_map, &Limits::default()).map_err(ApiError::from_varta)?;
    params.extend(id_params);

    let vql = format!("{name}.where(id == $target_id).update({patch_vql})");
    let out = state
        .session
        .query(&vql, params)
        .await
        .map_err(ApiError::from_varta)?;
    let affected = match out {
        QueryOutput::Mutated { affected } => affected,
        _ => 0,
    };
    Ok(Json(json!({ "affected": affected })))
}

async fn delete_row(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<DeleteRowReq>,
) -> Result<Json<JsonValue>, ApiError> {
    Catalog::validate_identifier(&name, &Limits::default()).map_err(ApiError::from_varta)?;
    let mut id_map = BTreeMap::new();
    id_map.insert("target_id".to_string(), req.id);
    let params = decode_params(&id_map, &Limits::default()).map_err(ApiError::from_varta)?;

    let vql = format!("{name}.where(id == $target_id).delete()");
    let out = state
        .session
        .query(&vql, params)
        .await
        .map_err(ApiError::from_varta)?;
    let affected = match out {
        QueryOutput::Mutated { affected } => affected,
        _ => 0,
    };
    Ok(Json(json!({ "affected": affected })))
}

async fn execute_vql(
    State(state): State<AppState>,
    Json(req): Json<QueryReq>,
) -> Result<Json<JsonValue>, ApiError> {
    let params = decode_params(&req.params, &Limits::default()).map_err(ApiError::from_varta)?;
    let started = Instant::now();
    let out = state
        .session
        .query(&req.vql, params)
        .await
        .map_err(ApiError::from_varta)?;
    let elapsed_ms = started.elapsed().as_millis();

    let payload = match out {
        QueryOutput::Rows { chunks, total_rows } => {
            let mut rows = Vec::with_capacity(total_rows);
            for chunk in chunks {
                for row in chunk {
                    rows.push(encode_row(&row));
                }
            }
            json!({
                "kind": "rows",
                "total_rows": total_rows,
                "rows": rows,
                "elapsed_ms": elapsed_ms,
            })
        }
        QueryOutput::Mutated { affected } => json!({
            "kind": "mutated",
            "affected": affected,
            "elapsed_ms": elapsed_ms,
        }),
        QueryOutput::Explain { plan } => json!({
            "kind": "explain",
            "plan": plan,
            "elapsed_ms": elapsed_ms,
        }),
    };
    Ok(Json(payload))
}

async fn get_cdc(
    State(state): State<AppState>,
    Query(q): Query<CdcQuery>,
) -> Result<Json<JsonValue>, ApiError> {
    let after_seq = q.after_seq.unwrap_or(0);
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let events = state
        .session
        .cdc_since(after_seq, limit)
        .map_err(ApiError::from_varta)?;

    let serialized: Vec<JsonValue> = events
        .into_iter()
        .map(|ev| {
            json!({
                "seq": ev.seq,
                "collection": ev.collection,
                "id": ev.id,
                "op": match ev.op {
                    CdcOp::Put => "PUT",
                    CdcOp::Delete => "DELETE",
                },
                "doc": ev.doc.map(|d| encode_row(&d)),
            })
        })
        .collect();
    Ok(Json(json!({ "events": serialized })))
}

async fn run_checkpoint(State(state): State<AppState>) -> Result<Json<JsonValue>, ApiError> {
    let seq = state
        .session
        .checkpoint()
        .await
        .map_err(ApiError::from_varta)?;
    Ok(Json(json!({ "checkpoint_seq": seq })))
}

async fn seed_endpoint(State(state): State<AppState>) -> Result<Json<JsonValue>, ApiError> {
    let seeded = seed_demo_data(&state.engine, &state.session)
        .await
        .map_err(ApiError::from_varta)?;
    Ok(Json(json!({ "seeded": seeded })))
}

async fn seed_demo_data(engine: &Engine, session: &Session) -> varta_types::Result<bool> {
    let catalog = engine.catalog_snapshot()?;
    if catalog.get_collection("users").is_ok() {
        return Ok(false);
    }

    let statements = [
        "create collection users",
        "create index users.email",
        "create index users.role",
        r#"users.insert({"id": 1, "name": "Andi Pratama", "email": "andi@vartadb.dev", "role": "admin", "active": true})"#,
        r#"users.insert({"id": 2, "name": "Budi Santoso", "email": "budi@vartadb.dev", "role": "engineer", "active": true})"#,
        r#"users.insert({"id": 3, "name": "Citra Lestari", "email": "citra@vartadb.dev", "role": "analyst", "active": true})"#,
        r#"users.insert({"id": 4, "name": "Dewi Kusuma", "email": "dewi@vartadb.dev", "role": "engineer", "active": true})"#,
        r#"users.insert({"id": 5, "name": "Eko Wijaya", "email": "eko@vartadb.dev", "role": "viewer", "active": false})"#,
        r#"users.insert({"id": 6, "name": "Fajar Nugroho", "email": "fajar@vartadb.dev", "role": "admin", "active": true})"#,
        "create collection products",
        "create index products.category",
        r#"products.insert({"id": 101, "sku": "VDB-PRO", "name": "VartaDB Cloud Pro", "category": "database", "price": 299})"#,
        r#"products.insert({"id": 102, "sku": "VDB-EDGE", "name": "VartaDB Edge Node", "category": "database", "price": 149})"#,
        r#"products.insert({"id": 103, "sku": "NVME-1T", "name": "NVMe Storage Pack", "category": "storage", "price": 199})"#,
        r#"products.insert({"id": 104, "sku": "TLS-KEY", "name": "TLS Hardware Key", "category": "security", "price": 89})"#,
        r#"products.insert({"id": 105, "sku": "VQL-BI", "name": "Analytics Connector", "category": "analytics", "price": 129})"#,
        "create collection orders",
        "create index orders.user_id",
        "create index orders.status",
        r#"orders.insert({"id": 1001, "user_id": 1, "product_id": 101, "qty": 2, "amount": 598, "status": "paid"})"#,
        r#"orders.insert({"id": 1002, "user_id": 2, "product_id": 102, "qty": 1, "amount": 149, "status": "shipped"})"#,
        r#"orders.insert({"id": 1003, "user_id": 3, "product_id": 105, "qty": 3, "amount": 387, "status": "paid"})"#,
        r#"orders.insert({"id": 1004, "user_id": 4, "product_id": 103, "qty": 2, "amount": 398, "status": "pending"})"#,
        r#"orders.insert({"id": 1005, "user_id": 1, "product_id": 104, "qty": 4, "amount": 356, "status": "paid"})"#,
        r#"orders.insert({"id": 1006, "user_id": 6, "product_id": 101, "qty": 1, "amount": 299, "status": "shipped"})"#,
    ];

    for stmt in statements {
        session.query(stmt, Params::new()).await?;
    }
    Ok(true)
}

async fn init_engine(args: &Args) -> Result<(Engine, String), Box<dyn std::error::Error>> {
    let (durability, mode_label) = match (&args.data_dir, &args.key_file) {
        (Some(dir), Some(key_file)) => {
            let key = EncryptionKey::load_from_file(key_file)?;
            let label = format!("Disk ({})", dir.display());
            (
                DurabilityMode::Disk {
                    data_dir: dir.clone(),
                    disk_config: DiskConfig {
                        encryption_key: Some(key),
                        ..DiskConfig::default()
                    },
                },
                label,
            )
        }
        (Some(_), None) => {
            return Err("when --data-dir is set, --key-file must also be provided".into());
        }
        (None, _) => (DurabilityMode::Memory, "Memory".to_string()),
    };

    let engine = Engine::open(EngineConfig {
        durability,
        ..EngineConfig::default()
    })
    .await?;
    Ok((engine, mode_label))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let (engine, mode_label) = init_engine(&args).await?;

    let owner_pass = SecretString::new("varta-admin-local-owner".to_string());
    let _ = engine.bootstrap_owner("admin", &owner_pass);
    let session = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: owner_pass,
        })
        .await?;

    if !args.no_seed {
        let _ = seed_demo_data(&engine, &session).await?;
    }

    let app = build_router(AppState {
        engine,
        session,
        mode_label,
    });

    let listener = tokio::net::TcpListener::bind(args.bind).await?;
    let addr = listener.local_addr()?;
    tracing::info!("VartaAdmin web console listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn spawn_test_server() -> Result<String, Box<dyn std::error::Error>> {
        let engine = Engine::open(EngineConfig::default()).await?;
        let pass = SecretString::new("test-owner-pass".to_string());
        engine.bootstrap_owner("admin", &pass)?;
        let session = engine
            .authenticate(Credentials {
                username: "admin".to_string(),
                password: pass,
            })
            .await?;
        seed_demo_data(&engine, &session).await?;

        let app = build_router(AppState {
            engine,
            session,
            mode_label: "Memory".to_string(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(format!("http://{addr}"))
    }

    #[tokio::test]
    async fn web_console_crud_and_vql_flow() -> Result<(), Box<dyn std::error::Error>> {
        let base = spawn_test_server().await?;
        let client = reqwest::Client::new();

        // 1. UI HTML loads
        let html = client.get(format!("{base}/")).send().await?.text().await?;
        assert!(html.contains("VartaDB"));

        // 2. /api/info lists seeded collections
        let info: JsonValue = client
            .get(format!("{base}/api/info"))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(info["collections"].as_array().map(Vec::len), Some(3));

        // 3. Browse users
        let browse: JsonValue = client
            .get(format!(
                "{base}/api/collections/users/rows?limit=10&offset=0"
            ))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(browse["total"], 6);

        // 4. Insert + Update + Delete row
        let ins: JsonValue = client
            .post(format!("{base}/api/collections/users/rows"))
            .json(&json!({
                "doc": { "id": 99, "name": "Test User", "email": "test@vartadb.dev", "role": "viewer", "active": true }
            }))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(ins["affected"], 1);

        let upd: JsonValue = client
            .post(format!("{base}/api/collections/users/rows/update"))
            .json(&json!({
                "id": 99,
                "patch": { "role": "admin" }
            }))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(upd["affected"], 1);

        let del: JsonValue = client
            .post(format!("{base}/api/collections/users/rows/delete"))
            .json(&json!({ "id": 99 }))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(del["affected"], 1);

        // 5. VQL Join + GroupBy query
        let vql_res: JsonValue = client
            .post(format!("{base}/api/query"))
            .json(&json!({
                "vql": "orders.group(status).aggregate(cnt = count(), revenue = sum(amount))",
                "params": {}
            }))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(vql_res["kind"], "rows");
        assert_eq!(vql_res["total_rows"], 3);

        Ok(())
    }
}

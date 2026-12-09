//! WordPress-style lightweight CMS sample application powered by VartaDB (`varta-cms`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use varta_core::{DurabilityMode, Engine, EngineConfig, Session};
use varta_protocol::{decode_params, encode_row};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, EncryptionKey, SecretString};
use varta_storage::DiskConfig;
use varta_types::{Limits, VartaError};

#[derive(Debug, Parser)]
#[command(
    name = "varta-cms",
    about = "Simple WordPress-style CMS powered by VartaDB"
)]
struct Args {
    /// HTTP listen address (e.g. 127.0.0.1:8091)
    #[arg(long, default_value = "127.0.0.1:8091")]
    bind: SocketAddr,

    /// Optional data directory for Disk durability mode (defaults to in-memory)
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Encryption key file (required when --data-dir is set)
    #[arg(long)]
    key_file: Option<PathBuf>,

    /// Disable automatic starter website seeding
    #[arg(long, default_value_t = false)]
    no_seed: bool,
}

#[derive(Debug, Clone)]
struct AppState {
    session: Session,
    mode_label: String,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: msg.into(),
        }
    }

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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SiteSettings {
    site_title: String,
    tagline: String,
    accent_color: String,
    footer_text: String,
}

impl Default for SiteSettings {
    fn default() -> Self {
        Self {
            site_title: "VartaPress".to_string(),
            tagline: "Fast, secure websites backed by VartaDB".to_string(),
            accent_color: "#00C4A7".to_string(),
            footer_text: "Powered by VartaDB & Rust".to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct PagePayload {
    id: Option<i64>,
    title: String,
    slug: String,
    hero_subtitle: String,
    status: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct PostPayload {
    id: Option<i64>,
    title: String,
    slug: String,
    category: String,
    author: String,
    excerpt: String,
    status: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct NavPayload {
    id: Option<i64>,
    label: String,
    href: String,
    sort_order: i64,
}

#[derive(Debug, Deserialize)]
struct DeleteReq {
    id: i64,
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(public_home))
        .route("/p/{slug}", get(public_page))
        .route("/blog", get(public_blog_index))
        .route("/blog/{slug}", get(public_blog_post))
        .route("/admin", get(serve_admin_ui))
        .route("/api/admin/state", get(admin_state))
        .route("/api/admin/pages", post(save_page))
        .route("/api/admin/pages/delete", post(delete_page))
        .route("/api/admin/posts", post(save_post))
        .route("/api/admin/posts/delete", post(delete_post))
        .route("/api/admin/nav", post(save_nav))
        .route("/api/admin/nav/delete", post(delete_nav))
        .route("/api/admin/settings", post(save_settings))
        .with_state(state)
}

async fn serve_admin_ui() -> Html<&'static str> {
    Html(include_str!("admin.html"))
}

fn make_params(pairs: Vec<(&str, JsonValue)>) -> Result<Params, ApiError> {
    let mut map = BTreeMap::new();
    for (k, v) in pairs {
        map.insert(k.to_string(), v);
    }
    decode_params(&map, &Limits::default()).map_err(ApiError::from_varta)
}

async fn query_rows(
    session: &Session,
    vql: &str,
    params: Params,
) -> Result<Vec<BTreeMap<String, JsonValue>>, ApiError> {
    let out = session
        .query(vql, params)
        .await
        .map_err(ApiError::from_varta)?;
    match out {
        QueryOutput::Rows { chunks, total_rows } => {
            let mut rows = Vec::with_capacity(total_rows);
            for chunk in chunks {
                for row in chunk {
                    rows.push(encode_row(&row));
                }
            }
            Ok(rows)
        }
        _ => Err(ApiError::bad_request("expected rows output")),
    }
}

async fn next_id(session: &Session, collection: &str) -> Result<i64, ApiError> {
    let vql = format!("{collection}.sort(id desc).limit(1)");
    let rows = query_rows(session, &vql, Params::new()).await?;
    let max_id = rows
        .first()
        .and_then(|r| r.get("id"))
        .and_then(JsonValue::as_i64)
        .unwrap_or(0);
    Ok(max_id + 1)
}

async fn load_settings(session: &Session) -> Result<SiteSettings, ApiError> {
    let rows = query_rows(session, "site_settings.where(id == 1)", Params::new()).await?;
    if let Some(row) = rows.first() {
        Ok(SiteSettings {
            site_title: row
                .get("site_title")
                .and_then(JsonValue::as_str)
                .unwrap_or("VartaPress")
                .to_string(),
            tagline: row
                .get("tagline")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            accent_color: row
                .get("accent_color")
                .and_then(JsonValue::as_str)
                .unwrap_or("#00C4A7")
                .to_string(),
            footer_text: row
                .get("footer_text")
                .and_then(JsonValue::as_str)
                .unwrap_or("Powered by VartaDB")
                .to_string(),
        })
    } else {
        Ok(SiteSettings::default())
    }
}

async fn load_nav(session: &Session) -> Result<Vec<BTreeMap<String, JsonValue>>, ApiError> {
    query_rows(session, "nav_items.sort(sort_order asc)", Params::new()).await
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn sanitize_color(c: &str) -> &str {
    if c.starts_with('#')
        && (c.len() == 4 || c.len() == 7)
        && c.chars().skip(1).all(|ch| ch.is_ascii_hexdigit())
    {
        c
    } else {
        "#00C4A7"
    }
}

fn render_simple_markdown(text: &str) -> String {
    let mut out = String::new();
    let mut in_list = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            if in_list {
                out.push_str("</ul>");
                in_list = false;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            if in_list {
                out.push_str("</ul>");
                in_list = false;
            }
            out.push_str(&format!("<h3>{}</h3>", escape_html(rest)));
        } else if let Some(rest) = line.strip_prefix("# ") {
            if in_list {
                out.push_str("</ul>");
                in_list = false;
            }
            out.push_str(&format!("<h2>{}</h2>", escape_html(rest)));
        } else if let Some(rest) = line.strip_prefix("- ") {
            if !in_list {
                out.push_str("<ul>");
                in_list = true;
            }
            out.push_str(&format!("<li>{}</li>", escape_html(rest)));
        } else {
            if in_list {
                out.push_str("</ul>");
                in_list = false;
            }
            out.push_str(&format!("<p>{}</p>", escape_html(line)));
        }
    }
    if in_list {
        out.push_str("</ul>");
    }
    out
}

fn render_public_shell(
    settings: &SiteSettings,
    nav: &[BTreeMap<String, JsonValue>],
    page_title: &str,
    body_html: &str,
) -> Html<String> {
    let accent = sanitize_color(&settings.accent_color);
    let mut nav_html = String::new();
    for item in nav {
        let label = item.get("label").and_then(JsonValue::as_str).unwrap_or("");
        let href = item.get("href").and_then(JsonValue::as_str).unwrap_or("/");
        nav_html.push_str(&format!(
            r#"<a href="{}">{}</a>"#,
            escape_html(href),
            escape_html(label)
        ));
    }

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>{title} — {site}</title>
  <style>
    :root {{ --navy: #0F2744; --accent: {accent}; --bg: #F8FAFC; --text: #1E293B; --muted: #64748B; }}
    * {{ box-sizing: border-box; }}
    body {{ margin: 0; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; color: var(--text); background: var(--bg); line-height: 1.65; }}
    header {{ background: var(--navy); color: #fff; border-bottom: 3px solid var(--accent); }}
    .wrap {{ max-width: 980px; margin: 0 auto; padding: 0 20px; }}
    .nav-bar {{ display: flex; justify-content: space-between; align-items: center; padding: 14px 0; flex-wrap: wrap; gap: 12px; }}
    .site-logo {{ font-size: 20px; font-weight: 800; color: #fff; text-decoration: none; }}
    .site-logo span {{ color: var(--accent); }}
    nav {{ display: flex; gap: 18px; align-items: center; flex-wrap: wrap; }}
    nav a {{ color: #E2E8F0; text-decoration: none; font-weight: 500; font-size: 14px; }}
    nav a:hover {{ color: var(--accent); }}
    .admin-link {{ background: var(--accent); color: #0A1B30 !important; padding: 5px 11px; border-radius: 6px; font-weight: 700 !important; }}
    .hero {{ background: linear-gradient(135deg, #0F2744 0%, #173A63 100%); color: #fff; padding: 44px 0; }}
    .hero h1 {{ margin: 0 0 8px 0; font-size: 34px; }}
    .hero p {{ margin: 0; color: #CBD5E1; font-size: 17px; }}
    main {{ padding: 30px 0 50px 0; }}
    .content-card {{ background: #fff; border: 1px solid #E2E8F0; border-radius: 10px; padding: 26px; margin-bottom: 24px; }}
    .post-grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr)); gap: 18px; }}
    .post-card {{ background: #fff; border: 1px solid #E2E8F0; border-radius: 10px; padding: 18px; display: flex; flex-direction: column; justify-content: space-between; }}
    .cat-pill {{ display: inline-block; font-size: 11px; font-weight: 700; text-transform: uppercase; color: #0F2744; background: rgba(0,196,167,0.18); padding: 2px 8px; border-radius: 999px; margin-bottom: 8px; }}
    .post-card h3 {{ margin: 4px 0 8px 0; }}
    .post-card a {{ color: var(--navy); text-decoration: none; font-weight: 700; }}
    .post-card a:hover {{ color: var(--accent); }}
    footer {{ background: #0F2744; color: #94A3B8; padding: 20px 0; font-size: 13px; text-align: center; }}
  </style>
</head>
<body>
  <header>
    <div class="wrap nav-bar">
      <a class="site-logo" href="/">{site}</a>
      <nav>
        {nav_html}
        <a class="admin-link" href="/admin">CMS Admin</a>
      </nav>
    </div>
  </header>
  {body_html}
  <footer>
    <div class="wrap">{footer}</div>
  </footer>
</body>
</html>"#,
        title = escape_html(page_title),
        site = escape_html(&settings.site_title),
        accent = accent,
        nav_html = nav_html,
        body_html = body_html,
        footer = escape_html(&settings.footer_text),
    );
    Html(html)
}

async fn public_home(State(state): State<AppState>) -> Result<Html<String>, ApiError> {
    let settings = load_settings(&state.session).await?;
    let nav = load_nav(&state.session).await?;
    let pages = query_rows(
        &state.session,
        r#"pages.where(slug == "home" and status == "published").limit(1)"#,
        Params::new(),
    )
    .await?;
    let posts = query_rows(
        &state.session,
        r#"posts.where(status == "published").sort(id desc).limit(6)"#,
        Params::new(),
    )
    .await?;

    let (hero_title, hero_sub, page_content) = if let Some(home) = pages.first() {
        (
            home.get("title")
                .and_then(JsonValue::as_str)
                .unwrap_or(&settings.site_title)
                .to_string(),
            home.get("hero_subtitle")
                .and_then(JsonValue::as_str)
                .unwrap_or(&settings.tagline)
                .to_string(),
            home.get("content")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
        )
    } else {
        (
            settings.site_title.clone(),
            settings.tagline.clone(),
            String::new(),
        )
    };

    let mut posts_html = String::new();
    for p in &posts {
        let slug = p.get("slug").and_then(JsonValue::as_str).unwrap_or("");
        let title = p.get("title").and_then(JsonValue::as_str).unwrap_or("");
        let excerpt = p.get("excerpt").and_then(JsonValue::as_str).unwrap_or("");
        let cat = p
            .get("category")
            .and_then(JsonValue::as_str)
            .unwrap_or("Blog");
        posts_html.push_str(&format!(
            r#"<article class="post-card">
              <div>
                <span class="cat-pill">{cat}</span>
                <h3><a href="/blog/{slug}">{title}</a></h3>
                <p style="color:var(--muted);font-size:14px;">{excerpt}</p>
              </div>
              <a href="/blog/{slug}" style="font-size:13px;">Read article &rarr;</a>
            </article>"#,
            cat = escape_html(cat),
            slug = escape_html(slug),
            title = escape_html(title),
            excerpt = escape_html(excerpt),
        ));
    }

    let body = format!(
        r#"<section class="hero"><div class="wrap"><h1>{h1}</h1><p>{sub}</p></div></section>
        <main class="wrap">
          <div class="content-card">{content}</div>
          <h2 style="color:var(--navy);margin-bottom:14px;">Latest Posts</h2>
          <div class="post-grid">{posts}</div>
        </main>"#,
        h1 = escape_html(&hero_title),
        sub = escape_html(&hero_sub),
        content = render_simple_markdown(&page_content),
        posts = posts_html,
    );

    Ok(render_public_shell(&settings, &nav, &hero_title, &body))
}

async fn public_page(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Html<String>, ApiError> {
    let settings = load_settings(&state.session).await?;
    let nav = load_nav(&state.session).await?;
    let params = make_params(vec![("slug", JsonValue::String(slug))])?;
    let pages = query_rows(
        &state.session,
        r#"pages.where(slug == $slug and status == "published").limit(1)"#,
        params,
    )
    .await?;
    let Some(page) = pages.first() else {
        return Err(ApiError::not_found("page not found"));
    };

    let title = page
        .get("title")
        .and_then(JsonValue::as_str)
        .unwrap_or("Page");
    let sub = page
        .get("hero_subtitle")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let content = page
        .get("content")
        .and_then(JsonValue::as_str)
        .unwrap_or("");

    let body = format!(
        r#"<section class="hero"><div class="wrap"><h1>{title}</h1><p>{sub}</p></div></section>
        <main class="wrap"><div class="content-card">{html}</div></main>"#,
        title = escape_html(title),
        sub = escape_html(sub),
        html = render_simple_markdown(content),
    );
    Ok(render_public_shell(&settings, &nav, title, &body))
}

async fn public_blog_index(State(state): State<AppState>) -> Result<Html<String>, ApiError> {
    let settings = load_settings(&state.session).await?;
    let nav = load_nav(&state.session).await?;
    let posts = query_rows(
        &state.session,
        r#"posts.where(status == "published").sort(id desc)"#,
        Params::new(),
    )
    .await?;

    let mut cards = String::new();
    for p in &posts {
        let slug = p.get("slug").and_then(JsonValue::as_str).unwrap_or("");
        let title = p.get("title").and_then(JsonValue::as_str).unwrap_or("");
        let excerpt = p.get("excerpt").and_then(JsonValue::as_str).unwrap_or("");
        let cat = p
            .get("category")
            .and_then(JsonValue::as_str)
            .unwrap_or("Blog");
        cards.push_str(&format!(
            r#"<article class="post-card">
              <div><span class="cat-pill">{cat}</span><h3><a href="/blog/{slug}">{title}</a></h3><p style="color:var(--muted);font-size:14px;">{excerpt}</p></div>
              <a href="/blog/{slug}" style="font-size:13px;">Read article &rarr;</a>
            </article>"#,
            cat = escape_html(cat),
            slug = escape_html(slug),
            title = escape_html(title),
            excerpt = escape_html(excerpt),
        ));
    }
    let body = format!(
        r#"<section class="hero"><div class="wrap"><h1>Blog</h1><p>Articles and updates</p></div></section>
        <main class="wrap"><div class="post-grid">{cards}</div></main>"#
    );
    Ok(render_public_shell(&settings, &nav, "Blog", &body))
}

async fn public_blog_post(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Html<String>, ApiError> {
    let settings = load_settings(&state.session).await?;
    let nav = load_nav(&state.session).await?;
    let params = make_params(vec![("slug", JsonValue::String(slug))])?;
    let posts = query_rows(
        &state.session,
        r#"posts.where(slug == $slug and status == "published").limit(1)"#,
        params,
    )
    .await?;
    let Some(post) = posts.first() else {
        return Err(ApiError::not_found("post not found"));
    };

    let title = post
        .get("title")
        .and_then(JsonValue::as_str)
        .unwrap_or("Post");
    let author = post
        .get("author")
        .and_then(JsonValue::as_str)
        .unwrap_or("Admin");
    let cat = post
        .get("category")
        .and_then(JsonValue::as_str)
        .unwrap_or("Blog");
    let content = post
        .get("content")
        .and_then(JsonValue::as_str)
        .unwrap_or("");

    let body = format!(
        r#"<section class="hero"><div class="wrap"><span class="cat-pill" style="background:rgba(255,255,255,0.16);color:#fff;">{cat}</span><h1>{title}</h1><p>By {author}</p></div></section>
        <main class="wrap"><div class="content-card">{html}</div><a href="/blog">&larr; Back to Blog</a></main>"#,
        cat = escape_html(cat),
        title = escape_html(title),
        author = escape_html(author),
        html = render_simple_markdown(content),
    );
    Ok(render_public_shell(&settings, &nav, title, &body))
}

async fn admin_state(State(state): State<AppState>) -> Result<Json<JsonValue>, ApiError> {
    let settings = load_settings(&state.session).await?;
    let nav_items = load_nav(&state.session).await?;
    let pages = query_rows(&state.session, "pages.sort(id asc)", Params::new()).await?;
    let posts = query_rows(&state.session, "posts.sort(id desc)", Params::new()).await?;

    Ok(Json(json!({
        "mode": state.mode_label,
        "settings": settings,
        "nav_items": nav_items,
        "pages": pages,
        "posts": posts,
    })))
}

async fn save_page(
    State(state): State<AppState>,
    Json(req): Json<PagePayload>,
) -> Result<Json<JsonValue>, ApiError> {
    if req.title.is_empty() || req.slug.is_empty() {
        return Err(ApiError::bad_request("title and slug are required"));
    }
    if let Some(id) = req.id {
        let params = make_params(vec![
            ("id", json!(id)),
            ("title", json!(req.title)),
            ("slug", json!(req.slug)),
            ("hero_subtitle", json!(req.hero_subtitle)),
            ("status", json!(req.status)),
            ("content", json!(req.content)),
        ])?;
        state
            .session
            .query(
                r#"pages.where(id == $id).update({"title": $title, "slug": $slug, "hero_subtitle": $hero_subtitle, "status": $status, "content": $content})"#,
                params,
            )
            .await
            .map_err(ApiError::from_varta)?;
        Ok(Json(json!({ "id": id })))
    } else {
        let id = next_id(&state.session, "pages").await?;
        let params = make_params(vec![
            ("id", json!(id)),
            ("title", json!(req.title)),
            ("slug", json!(req.slug)),
            ("hero_subtitle", json!(req.hero_subtitle)),
            ("status", json!(req.status)),
            ("content", json!(req.content)),
        ])?;
        state
            .session
            .query(
                r#"pages.insert({"id": $id, "title": $title, "slug": $slug, "hero_subtitle": $hero_subtitle, "status": $status, "content": $content})"#,
                params,
            )
            .await
            .map_err(ApiError::from_varta)?;
        Ok(Json(json!({ "id": id })))
    }
}

async fn delete_page(
    State(state): State<AppState>,
    Json(req): Json<DeleteReq>,
) -> Result<Json<JsonValue>, ApiError> {
    let params = make_params(vec![("id", json!(req.id))])?;
    state
        .session
        .query("pages.where(id == $id).delete()", params)
        .await
        .map_err(ApiError::from_varta)?;
    Ok(Json(json!({ "deleted": req.id })))
}

async fn save_post(
    State(state): State<AppState>,
    Json(req): Json<PostPayload>,
) -> Result<Json<JsonValue>, ApiError> {
    if req.title.is_empty() || req.slug.is_empty() {
        return Err(ApiError::bad_request("title and slug are required"));
    }
    if let Some(id) = req.id {
        let params = make_params(vec![
            ("id", json!(id)),
            ("title", json!(req.title)),
            ("slug", json!(req.slug)),
            ("category", json!(req.category)),
            ("author", json!(req.author)),
            ("excerpt", json!(req.excerpt)),
            ("status", json!(req.status)),
            ("content", json!(req.content)),
        ])?;
        state
            .session
            .query(
                r#"posts.where(id == $id).update({"title": $title, "slug": $slug, "category": $category, "author": $author, "excerpt": $excerpt, "status": $status, "content": $content})"#,
                params,
            )
            .await
            .map_err(ApiError::from_varta)?;
        Ok(Json(json!({ "id": id })))
    } else {
        let id = next_id(&state.session, "posts").await?;
        let params = make_params(vec![
            ("id", json!(id)),
            ("title", json!(req.title)),
            ("slug", json!(req.slug)),
            ("category", json!(req.category)),
            ("author", json!(req.author)),
            ("excerpt", json!(req.excerpt)),
            ("status", json!(req.status)),
            ("content", json!(req.content)),
        ])?;
        state
            .session
            .query(
                r#"posts.insert({"id": $id, "title": $title, "slug": $slug, "category": $category, "author": $author, "excerpt": $excerpt, "status": $status, "content": $content})"#,
                params,
            )
            .await
            .map_err(ApiError::from_varta)?;
        Ok(Json(json!({ "id": id })))
    }
}

async fn delete_post(
    State(state): State<AppState>,
    Json(req): Json<DeleteReq>,
) -> Result<Json<JsonValue>, ApiError> {
    let params = make_params(vec![("id", json!(req.id))])?;
    state
        .session
        .query("posts.where(id == $id).delete()", params)
        .await
        .map_err(ApiError::from_varta)?;
    Ok(Json(json!({ "deleted": req.id })))
}

async fn save_nav(
    State(state): State<AppState>,
    Json(req): Json<NavPayload>,
) -> Result<Json<JsonValue>, ApiError> {
    if req.label.is_empty() || req.href.is_empty() {
        return Err(ApiError::bad_request("label and href are required"));
    }
    if let Some(id) = req.id {
        let params = make_params(vec![
            ("id", json!(id)),
            ("label", json!(req.label)),
            ("href", json!(req.href)),
            ("sort_order", json!(req.sort_order)),
        ])?;
        state
            .session
            .query(
                r#"nav_items.where(id == $id).update({"label": $label, "href": $href, "sort_order": $sort_order})"#,
                params,
            )
            .await
            .map_err(ApiError::from_varta)?;
        Ok(Json(json!({ "id": id })))
    } else {
        let id = next_id(&state.session, "nav_items").await?;
        let params = make_params(vec![
            ("id", json!(id)),
            ("label", json!(req.label)),
            ("href", json!(req.href)),
            ("sort_order", json!(req.sort_order)),
        ])?;
        state
            .session
            .query(
                r#"nav_items.insert({"id": $id, "label": $label, "href": $href, "sort_order": $sort_order})"#,
                params,
            )
            .await
            .map_err(ApiError::from_varta)?;
        Ok(Json(json!({ "id": id })))
    }
}

async fn delete_nav(
    State(state): State<AppState>,
    Json(req): Json<DeleteReq>,
) -> Result<Json<JsonValue>, ApiError> {
    let params = make_params(vec![("id", json!(req.id))])?;
    state
        .session
        .query("nav_items.where(id == $id).delete()", params)
        .await
        .map_err(ApiError::from_varta)?;
    Ok(Json(json!({ "deleted": req.id })))
}

async fn save_settings(
    State(state): State<AppState>,
    Json(req): Json<SiteSettings>,
) -> Result<Json<JsonValue>, ApiError> {
    let params = make_params(vec![
        ("site_title", json!(req.site_title)),
        ("tagline", json!(req.tagline)),
        ("accent_color", json!(req.accent_color)),
        ("footer_text", json!(req.footer_text)),
    ])?;
    state
        .session
        .query(
            r#"site_settings.where(id == 1).update({"site_title": $site_title, "tagline": $tagline, "accent_color": $accent_color, "footer_text": $footer_text})"#,
            params,
        )
        .await
        .map_err(ApiError::from_varta)?;
    Ok(Json(json!({ "updated": true })))
}

async fn ensure_schema_and_seed(
    engine: &Engine,
    session: &Session,
    seed: bool,
) -> varta_types::Result<()> {
    let catalog = engine.catalog_snapshot()?;
    if catalog.get_collection("site_settings").is_ok() {
        return Ok(());
    }

    let schema_stmts = [
        "create collection site_settings",
        "create collection nav_items",
        "create collection pages",
        "create index pages.slug",
        "create collection posts",
        "create index posts.slug",
        "create index posts.status",
    ];
    for s in schema_stmts {
        session.query(s, Params::new()).await?;
    }

    if !seed {
        return Ok(());
    }

    let seed_stmts = [
        r##"site_settings.insert({"id": 1, "site_title": "VartaPress", "tagline": "Simple, fast websites powered by VartaDB & Rust", "accent_color": "#00C4A7", "footer_text": "Built with VartaPress CMS on VartaDB"})"##,
        r##"nav_items.insert({"id": 1, "label": "Home", "href": "/", "sort_order": 1})"##,
        r##"nav_items.insert({"id": 2, "label": "About", "href": "/p/about", "sort_order": 2})"##,
        r##"nav_items.insert({"id": 3, "label": "Services", "href": "/p/services", "sort_order": 3})"##,
        r##"nav_items.insert({"id": 4, "label": "Blog", "href": "/blog", "sort_order": 4})"##,
        r##"pages.insert({"id": 1, "title": "Welcome to VartaPress", "slug": "home", "hero_subtitle": "A lightweight WordPress-style CMS built with Rust and VartaDB.", "status": "published", "content": "# Why VartaPress?\nVartaPress stores your pages, blog posts, navigation menus, and site theme directly inside VartaDB collections with MVCC transactions.\n## Easy Web Structure\n- Create custom pages in seconds at /admin\n- Arrange your top navbar menu without touching code\n- Publish or draft blog posts anytime"})"##,
        r##"pages.insert({"id": 2, "title": "About Us", "slug": "about", "hero_subtitle": "Engineering reliability meets content simplicity.", "status": "published", "content": "# Our Story\nWe built this CMS example to show how easy it is to power dynamic websites using VartaDB and VQL.\n- Zero external database setup required\n- Encrypted Disk mode available with one flag"})"##,
        r##"pages.insert({"id": 3, "title": "Services", "slug": "services", "hero_subtitle": "What we build with VartaDB.", "status": "published", "content": "# Capabilities\n- High-speed embedded MVCC storage\n- Real-time Change Data Capture (CDC)\n- Simple VQL query pipelines"})"##,
        r##"posts.insert({"id": 1, "title": "Getting Started with VartaPress CMS", "slug": "getting-started", "category": "Tutorial", "author": "Daniel", "excerpt": "Learn how to create pages, arrange menus, and publish posts in under 5 minutes.", "status": "published", "content": "# Welcome!\nOpen /admin to customize your site title, add new pages, and manage your navigation bar.\n## Next Steps\n- Edit the Home page\n- Add a Contact page at /p/contact\n- Link it in Menus / Navbar"})"##,
        r##"posts.insert({"id": 2, "title": "How VartaDB Powers This Website", "slug": "how-vartadb-powers-cms", "category": "Architecture", "author": "Daniel", "excerpt": "Inside the 4 collections that drive pages, posts, menus, and theme settings.", "status": "published", "content": "# Under the Hood\nEvery page, post, and menu item is stored as a JSON document in VartaDB.\n- site_settings stores branding\n- nav_items controls header links\n- pages & posts store published and draft content"})"##,
    ];

    for s in seed_stmts {
        session.query(s, Params::new()).await?;
    }
    Ok(())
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

    let owner_pass = SecretString::new("varta-cms-local-owner".to_string());
    let _ = engine.bootstrap_owner("admin", &owner_pass);
    let session = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: owner_pass,
        })
        .await?;

    ensure_schema_and_seed(&engine, &session, !args.no_seed).await?;

    let app = build_router(AppState {
        session,
        mode_label,
    });

    let listener = tokio::net::TcpListener::bind(args.bind).await?;
    let addr = listener.local_addr()?;
    tracing::info!("VartaPress CMS live at http://{addr} (Admin: http://{addr}/admin)");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn spawn_test_cms() -> Result<String, Box<dyn std::error::Error>> {
        let engine = Engine::open(EngineConfig::default()).await?;
        let pass = SecretString::new("test-cms-pass".to_string());
        engine.bootstrap_owner("admin", &pass)?;
        let session = engine
            .authenticate(Credentials {
                username: "admin".to_string(),
                password: pass,
            })
            .await?;
        ensure_schema_and_seed(&engine, &session, true).await?;

        let app = build_router(AppState {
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
    async fn cms_public_and_admin_workflow() -> Result<(), Box<dyn std::error::Error>> {
        let base = spawn_test_cms().await?;
        let client = reqwest::Client::new();

        // 1. Public home page renders seeded content
        let home = client.get(format!("{base}/")).send().await?.text().await?;
        assert!(home.contains("Welcome to VartaPress"));

        // 2. Create a custom page via CMS Admin API and verify /p/pricing renders it
        let page_res = client
            .post(format!("{base}/api/admin/pages"))
            .json(&json!({
                "id": null,
                "title": "Pricing Plans",
                "slug": "pricing",
                "hero_subtitle": "Simple transparent pricing",
                "status": "published",
                "content": "# Starter\nFree forever for local dev."
            }))
            .send()
            .await?;
        assert_eq!(page_res.status(), StatusCode::OK);

        let pricing_html = client
            .get(format!("{base}/p/pricing"))
            .send()
            .await?
            .text()
            .await?;
        assert!(pricing_html.contains("Pricing Plans"));
        assert!(pricing_html.contains("Free forever for local dev."));

        // 3. Add a navbar item and update site title
        let nav_res = client
            .post(format!("{base}/api/admin/nav"))
            .json(&json!({
                "id": null,
                "label": "Pricing",
                "href": "/p/pricing",
                "sort_order": 5
            }))
            .send()
            .await?;
        assert_eq!(nav_res.status(), StatusCode::OK);

        let set_res = client
            .post(format!("{base}/api/admin/settings"))
            .json(&json!({
                "site_title": "MyCustomSite",
                "tagline": "Custom tagline",
                "accent_color": "#2563EB",
                "footer_text": "Copyright 2026"
            }))
            .send()
            .await?;
        assert_eq!(set_res.status(), StatusCode::OK);

        let updated_home = client.get(format!("{base}/")).send().await?.text().await?;
        assert!(updated_home.contains("MyCustomSite"));
        assert!(updated_home.contains("/p/pricing"));

        Ok(())
    }
}

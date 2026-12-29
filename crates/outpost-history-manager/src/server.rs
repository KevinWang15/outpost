//! Loopback HTTP server serving the embedded Web UI and JSON management API.

use crate::db::gc_and_vacuum;
use crate::deleter::{
    execute_delete, find_related_items, preview_delete, preview_item_with_query, run_scan,
    search_items_content, ManagerConfig, ScanSnapshot,
};
use crate::model::DeleteRequest;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::RwLock;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

const INDEX_HTML_TEMPLATE: &str = include_str!("../assets/index.html");
const STYLE_CSS: &str = include_str!("../assets/style.css");
const APP_JS: &str = include_str!("../assets/app.js");

const TOKEN_HEADER: &str = "x-history-manager-token";

pub struct AppState {
    pub config: RwLock<ManagerConfig>,
    pub snapshot: RwLock<ScanSnapshot>,
    /// Serializes scans & mutations so two concurrent deletes cannot race on SQLite/filesystem.
    pub op_lock: AsyncMutex<()>,
    pub csrf_token: String,
}

impl AppState {
    pub fn new(config: ManagerConfig) -> Arc<Self> {
        let initial = run_scan(&config);
        let csrf_token = uuid::Uuid::new_v4().simple().to_string();
        Arc::new(Self {
            config: RwLock::new(config),
            snapshot: RwLock::new(initial),
            op_lock: AsyncMutex::new(()),
            csrf_token,
        })
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/assets/style.css", get(serve_css))
        .route("/assets/app.js", get(serve_js))
        .route("/api/scan", get(get_scan))
        .route("/api/rescan", post(post_rescan))
        .route("/api/search", get(get_search))
        .route("/api/related", get(get_related))
        .route("/api/preview", get(get_preview))
        .route("/api/delete/preview", post(post_delete_preview))
        .route("/api/delete", post(post_delete))
        .route("/api/db/gc", post(post_db_gc))
        .with_state(state)
}

fn check_csrf(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let provided = headers
        .get(TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if provided != state.csrf_token {
        return Some(error_response(
            StatusCode::FORBIDDEN,
            "Missing or invalid session token. Reload the page and try again.",
        ));
    }
    None
}

fn error_response(status: StatusCode, msg: impl Into<String>) -> Response {
    let body = Json(json!({ "error": msg.into() }));
    let mut res = (status, body).into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    res
}

fn json_no_store(val: Value) -> Response {
    let mut res = Json(val).into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    res
}

async fn serve_index(State(state): State<Arc<AppState>>) -> Response {
    let html = INDEX_HTML_TEMPLATE.replace("__HM_CSRF_TOKEN__", &state.csrf_token);
    let mut res = Html(html).into_response();
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

async fn serve_css() -> Response {
    let mut res = (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
        .into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    res
}

async fn serve_js() -> Response {
    let mut res = (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
        .into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    res
}

async fn get_scan(State(state): State<Arc<AppState>>) -> Response {
    let report = state.snapshot.read().report.clone();
    json_no_store(serde_json::to_value(report).unwrap_or(Value::Null))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RescanBody {
    #[serde(default)]
    history_db: Option<String>,
    #[serde(default)]
    machine_id: Option<String>,
}

async fn post_rescan(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<RescanBody>>,
) -> Response {
    if let Some(res) = check_csrf(&state, &headers) {
        return res;
    }
    let _guard = state.op_lock.lock().await;
    if let Some(Json(req)) = body {
        let mut cfg = state.config.write();
        if let Some(raw_db) = req.history_db {
            let trimmed = raw_db.trim();
            cfg.history_db = if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            };
        }
        if let Some(raw_mid) = req.machine_id {
            let trimmed = raw_mid.trim();
            cfg.machine_id = if trimmed.is_empty() || trimmed == "__all__" {
                None
            } else {
                Some(trimmed.to_owned())
            };
        }
    }
    let cfg = state.config.read().clone();
    let new_snap = match tokio::task::spawn_blocking(move || run_scan(&cfg)).await {
        Ok(s) => s,
        Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let report = new_snap.report.clone();
    *state.snapshot.write() = new_snap;
    json_no_store(serde_json::to_value(report).unwrap_or(Value::Null))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewQuery {
    id: String,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    whole_word: Option<bool>,
}

async fn get_preview(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PreviewQuery>,
) -> Response {
    let snap = state.snapshot.read().clone();
    let id = query.id;
    let q = query.q;
    let role = query.role.unwrap_or_else(|| "conversation".to_owned());
    let whole_word = query.whole_word.unwrap_or(true);
    match tokio::task::spawn_blocking(move || {
        preview_item_with_query(&snap, &id, q.as_deref(), &role, whole_word)
    })
    .await
    {
        Ok(Ok(preview)) => json_no_store(serde_json::to_value(preview).unwrap_or(Value::Null)),
        Ok(Err(err)) => error_response(StatusCode::NOT_FOUND, err.to_string()),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchQuery {
    q: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    include_lineage: Option<bool>,
    #[serde(default)]
    whole_word: Option<bool>,
}

async fn get_search(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Response {
    let snap = state.snapshot.read().clone();
    let q = query.q;
    let role = query.role.unwrap_or_else(|| "conversation".to_owned());
    let include_lineage = query.include_lineage.unwrap_or(true);
    let whole_word = query.whole_word.unwrap_or(true);
    match tokio::task::spawn_blocking(move || {
        search_items_content(&snap, &q, &role, include_lineage, whole_word)
    })
    .await
    {
        Ok(Ok(resp)) => json_no_store(serde_json::to_value(resp).unwrap_or(Value::Null)),
        Ok(Err(err)) => error_response(StatusCode::BAD_REQUEST, err.to_string()),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct RelatedQuery {
    id: String,
}

async fn get_related(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RelatedQuery>,
) -> Response {
    let snap = state.snapshot.read().clone();
    let id = query.id;
    match tokio::task::spawn_blocking(move || find_related_items(&snap, &id)).await {
        Ok(Ok(resp)) => json_no_store(serde_json::to_value(resp).unwrap_or(Value::Null)),
        Ok(Err(err)) => error_response(StatusCode::NOT_FOUND, err.to_string()),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn post_delete_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DeleteRequest>,
) -> Response {
    if let Some(res) = check_csrf(&state, &headers) {
        return res;
    }
    if req.item_ids.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "No items selected.");
    }
    let snap = state.snapshot.read().clone();
    match tokio::task::spawn_blocking(move || preview_delete(&snap, &req)).await {
        Ok(Ok(preview)) => json_no_store(serde_json::to_value(preview).unwrap_or(Value::Null)),
        Ok(Err(err)) => error_response(StatusCode::BAD_REQUEST, err.to_string()),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn post_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DeleteRequest>,
) -> Response {
    if let Some(res) = check_csrf(&state, &headers) {
        return res;
    }
    if req.item_ids.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "No items selected.");
    }
    let _guard = state.op_lock.lock().await;
    let snap = state.snapshot.read().clone();
    let cfg = state.config.read().clone();

    let res = tokio::task::spawn_blocking(move || {
        let delete_report = execute_delete(&snap, &req)?;
        let fresh = run_scan(&cfg);
        Ok::<_, anyhow::Error>((delete_report, fresh))
    })
    .await;

    match res {
        Ok(Ok((delete_report, fresh))) => {
            let scan_report = fresh.report.clone();
            *state.snapshot.write() = fresh;
            json_no_store(json!({
                "report": delete_report,
                "scan": scan_report,
            }))
        }
        Ok(Err(err)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn post_db_gc(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(res) = check_csrf(&state, &headers) {
        return res;
    }
    let _guard = state.op_lock.lock().await;
    let db_path = match state.snapshot.read().active_history_db.clone() {
        Some(p) => p,
        None => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "No active history.sqlite database loaded.",
            );
        }
    };
    let cfg = state.config.read().clone();
    let res = tokio::task::spawn_blocking(move || {
        let gc = gc_and_vacuum(&db_path)?;
        let fresh = run_scan(&cfg);
        Ok::<_, anyhow::Error>((gc, fresh))
    })
    .await;

    match res {
        Ok(Ok((gc, fresh))) => {
            let scan_report = fresh.report.clone();
            *state.snapshot.write() = fresh;
            json_no_store(json!({
                "gc": gc,
                "scan": scan_report,
            }))
        }
        Ok(Err(err)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

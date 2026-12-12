//! Account-scoped history search, conversation context, indexing status and model setup.

use crate::app::{respond, AppState};
use crate::error::{ServerError, ServerResult};
use crate::history::{EmbeddingConfigInput, HistoryStatus};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{MethodRouter, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct ModelFileQuery {
    file: String,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/history/search", history_read("search_history"))
        .route("/api/history/context", history_read("read_context"))
        .route("/api/history/message", history_read("read_message"))
        .route("/api/history/status", get(get_history_status))
        .route("/api/history/refresh", post(refresh_history))
        .route("/api/history/retry", post(retry_history_embeddings))
        .route("/api/history/config", put(update_history_config))
        .route(
            "/api/history/model-file",
            put(upload_history_model_file).layer(DefaultBodyLimit::disable()),
        )
}

// Keep private queries and cursors out of URLs. Only the three read
// operations above are exposed, with the same scope checks as MCP.
fn history_read(tool: &'static str) -> MethodRouter<AppState> {
    post(move |State(state): State<AppState>, headers: HeaderMap, Json(args): Json<Value>| async move {
        let res = async {
            let owner = state.deployment.owner_from_headers(&headers).await?;
            state.history.call(&owner, tool, args).await.map(Json)
        }
        .await;
        respond(&state, res)
    })
    .layer(DefaultBodyLimit::max(32 * 1024))
}

async fn get_history_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let status = state.history.status(&owner).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

async fn refresh_history(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let status = state.history.refresh_status(&owner).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

async fn retry_history_embeddings(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let status = state.history.retry_embeddings(&owner).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

async fn update_history_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<EmbeddingConfigInput>,
) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let status = state.history.update_embedding_config(&owner, input).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

async fn upload_history_model_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ModelFileQuery>,
    body: Body,
) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let file = query.file.trim().to_owned();
        if file.is_empty() {
            return Err(ServerError::bad_request("Model filename is required."));
        }
        let status = state.history.install_model_file(&owner, file, body).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

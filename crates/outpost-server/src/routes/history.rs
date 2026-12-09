//! History search index status, refresh, embedding retry, download config, and local model upload.

use crate::app::{respond, AppState};
use crate::error::{ServerError, ServerResult};
use crate::history::{EmbeddingConfigInput, HistoryStatus};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct ModelFileQuery {
    file: String,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/history/status", get(get_history_status))
        .route("/api/history/refresh", post(refresh_history))
        .route("/api/history/retry", post(retry_history_embeddings))
        .route("/api/history/config", put(update_history_config))
        .route(
            "/api/history/model-file",
            put(upload_history_model_file).layer(DefaultBodyLimit::disable()),
        )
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

//! Chat WebSocket (`/api/chat`) and true end-to-end streaming file routes (`/api/chat/files/*`,
//! `/api/chat/channels/*/files*`) authenticated via `ChatTokens` bearer grants.

use crate::app::{respond, AppState};
use crate::auth::Owner;
use crate::error::{ServerError, ServerResult};
use crate::signed::{encode_rfc5987_filename, ViewedFile};
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use outpost_protocol::files::{
    is_session_file_id, is_valid_session_file_name, MAX_SESSION_FILE_BYTES,
};
use outpost_protocol::validate::is_uuid_lower;
use serde::Deserialize;
use serde_json::json;
use tokio_util::io::ReaderStream;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/chat", get(chat_ws))
        .route(
            "/api/chat/files/{target_id}/{session_id}",
            get(list_chat_session_files)
                .post(upload_chat_session_file_streaming)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/chat/files/{target_id}/{session_id}/{file_id}",
            get(download_chat_session_file_streaming).delete(delete_chat_session_file),
        )
        .route(
            "/api/chat/files/{target_id}/{session_id}/{file_id}/view",
            post(create_chat_session_file_view),
        )
        .route(
            "/api/chat/channels/{channel_id}/files",
            get(list_chat_channel_files)
                .post(stage_chat_channel_file_streaming)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/chat/channels/{channel_id}/files/{file_id}",
            get(download_chat_channel_file_streaming),
        )
        .route(
            "/api/chat/channels/{channel_id}/files/{file_id}/view",
            post(create_chat_channel_file_view),
        )
}

#[derive(Deserialize)]
struct ChatWsQuery {
    protocol: Option<String>,
}

async fn chat_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ChatWsQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let owner = state.deployment.owner_from_headers(&headers).await.ok();
    let chat_server = state.chat_server.clone();
    ws.on_upgrade(move |socket| chat_server.accept(socket, state, q.protocol, owner))
}

fn chat_owner(state: &AppState, headers: &HeaderMap) -> ServerResult<Owner> {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let token = auth.strip_prefix("Bearer ").unwrap_or("");
    if token.is_empty()
        || token.len() > 4096
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(ServerError::unauthorized(
            "This chat authorization expired. Reload the page.",
        ));
    }
    let owner = state.chat.tokens.authorize(token).ok_or_else(|| {
        ServerError::unauthorized("This chat authorization expired. Reload the page.")
    })?;
    if !state.desktop.active(&owner) {
        return Err(ServerError::unauthorized(
            "This chat authorization expired. Reload the page.",
        ));
    }
    Ok(owner)
}

#[derive(Deserialize)]
struct UploadQuery {
    name: Option<String>,
}

async fn list_chat_session_files(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        let files = state.files.list(&ctx, &session_id, None).await?;
        Ok(Json(files).into_response())
    }
    .await;
    respond(&state, res)
}

async fn upload_chat_session_file_streaming(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        let _permit = state.chat_upload_limiter.acquire(&owner.user_id)?;
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        let name = q.name.as_deref().unwrap_or("");
        if !is_valid_session_file_name(name) {
            return Err(ServerError::bad_request(
                "Use a filename without folders or control characters.",
            ));
        }
        let size: u64 = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| {
                ServerError::bad_request("Content-Length header is required for file upload.")
            })?;
        if size > MAX_SESSION_FILE_BYTES {
            return Err(ServerError::payload_too_large(
                "Session files can be up to 256 MiB.",
            ));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        let stream = body.into_data_stream();
        let file = state
            .files
            .receive_stream(&ctx, &session_id, name, size, stream, None)
            .await?;
        Ok((StatusCode::CREATED, Json(file)).into_response())
    }
    .await;
    respond(&state, res)
}

async fn download_chat_session_file_streaming(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id, file_id)): Path<(String, String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        let permit = state.chat_download_limiter.acquire(&owner.user_id)?;
        let ctx = state.resolve(&owner, &target_id).await?;
        let (file, mut stream) = state
            .files
            .open_read_stream(&ctx, &session_id, &file_id, None)
            .await?;
        if !state.desktop.active(&owner) {
            return Err(ServerError::unauthorized("Sign-in ended. Connect again."));
        }
        // Forward through a bounded channel holding the RAII transfer permit until EOF or client drop.
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(16);
        tokio::spawn(async move {
            let _guard = permit;
            while let Some(item) = stream.next().await {
                if tx.send(item).await.is_err() {
                    break;
                }
            }
        });
        let mut resp = Response::new(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        ));
        *resp.status_mut() = StatusCode::OK;
        let h = resp.headers_mut();
        if let Ok(ct) = HeaderValue::from_str(file.media_type.as_str()) {
            h.insert(header::CONTENT_TYPE, ct);
        }
        let cd = format!(
            "attachment; filename*=UTF-8''{}",
            encode_rfc5987_filename(&file.name)
        );
        if let Ok(v) = HeaderValue::from_str(&cd) {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
        if let Ok(cl) = HeaderValue::from_str(&file.size.to_string()) {
            h.insert(header::CONTENT_LENGTH, cl);
        }
        Ok(resp)
    }
    .await;
    respond(&state, res)
}

async fn create_chat_session_file_view(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id, file_id)): Path<(String, String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        let _ = state.resolve(&owner, &target_id).await?;
        let url = state.file_views.url(
            &owner,
            &ViewedFile::Session { target_id, session_id, file_id },
        );
        Ok(Json(json!({ "url": url })).into_response())
    }
    .await;
    respond(&state, res)
}

async fn delete_chat_session_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id, file_id)): Path<(String, String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        state.files.remove(&ctx, &session_id, &file_id).await?;
        Ok(Json(json!({ "ok": true })).into_response())
    }
    .await;
    respond(&state, res)
}

async fn stage_chat_channel_file_streaming(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        let _permit = state.chat_upload_limiter.acquire(&owner.user_id)?;
        if !is_uuid_lower(&channel_id) {
            return Err(ServerError::bad_request("Invalid channel."));
        }
        let name = q.name.as_deref().unwrap_or("");
        if !is_valid_session_file_name(name) {
            return Err(ServerError::bad_request(
                "Use a filename without folders or control characters.",
            ));
        }
        let stream = body.into_data_stream();
        let file = state
            .chat
            .stage_channel_file(&owner, &channel_id, name, stream)
            .await?;
        Ok((StatusCode::CREATED, Json(file)).into_response())
    }
    .await;
    respond(&state, res)
}

async fn list_chat_channel_files(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        if !is_uuid_lower(&channel_id) {
            return Err(ServerError::bad_request("Invalid channel."));
        }
        let files = state.chat.list_channel_files(&owner, &channel_id).await?;
        Ok(Json(files).into_response())
    }
    .await;
    respond(&state, res)
}

async fn download_chat_channel_file_streaming(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((channel_id, file_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        if !is_uuid_lower(&channel_id) {
            return Err(ServerError::bad_request("Invalid channel."));
        }
        let (meta, file) = state
            .chat
            .open_channel_file(&owner, &channel_id, &file_id)
            .await?;
        let stream = ReaderStream::with_capacity(file, 64 * 1024);
        let mut resp = Response::new(Body::from_stream(stream));
        *resp.status_mut() = StatusCode::OK;
        let h = resp.headers_mut();
        if let Ok(ct) = HeaderValue::from_str(meta.media_type.as_str()) {
            h.insert(header::CONTENT_TYPE, ct);
        }
        let cd = format!(
            "attachment; filename*=UTF-8''{}",
            encode_rfc5987_filename(&meta.name)
        );
        if let Ok(v) = HeaderValue::from_str(&cd) {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
        if let Ok(cl) = HeaderValue::from_str(&meta.size.to_string()) {
            h.insert(header::CONTENT_LENGTH, cl);
        }
        Ok(resp)
    }
    .await;
    respond(&state, res)
}

async fn create_chat_channel_file_view(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((channel_id, file_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers)?;
        if !is_uuid_lower(&channel_id) {
            return Err(ServerError::bad_request("Invalid channel."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        let url = state
            .file_views
            .url(&owner, &ViewedFile::Channel { channel_id, file_id });
        Ok(Json(json!({ "url": url })).into_response())
    }
    .await;
    respond(&state, res)
}

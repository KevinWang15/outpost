//! Chat WebSocket (`/api/chat`) and true end-to-end streaming file routes (`/api/chat/files/*`,
//! `/api/chat/channels/*/files*`) authenticated via `ChatTokens` bearer grants.

use super::sessions::attachment_response;
use crate::app::{respond, AppState};
use crate::auth::Owner;
use crate::error::{ServerError, ServerResult};
use crate::signed::{FileAction, ViewedFile};
use axum::Json;
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::StreamExt;
use outpost_protocol::files::{
    is_session_file_id, is_valid_session_file_name, MAX_SESSION_FILE_BYTES,
};
use outpost_protocol::validate::is_uuid_lower;
use serde::Deserialize;
use serde_json::json;
use tokio_util::io::ReaderStream;

pub(super) fn routes() -> super::Routes {
    vec![
        (super::CHAT, get(chat_ws).connect(chat_ws)),
        ("/api/chat/downloads/{token}", get(download_chat_file)),
        (
            "/api/chat/files/{target_id}/{session_id}",
            get(list_chat_session_files)
                .post(upload_chat_session_file_streaming)
                .layer(DefaultBodyLimit::disable()),
        ),
        (
            "/api/chat/files/{target_id}/{session_id}/{file_id}",
            get(download_chat_session_file_streaming).delete(delete_chat_session_file),
        ),
        (
            "/api/chat/files/{target_id}/{session_id}/{file_id}/{action}",
            post(create_chat_session_file_link),
        ),
        (
            "/api/chat/channels/{channel_id}/files",
            get(list_chat_channel_files)
                .post(stage_chat_channel_file_streaming)
                .layer(DefaultBodyLimit::disable()),
        ),
        (
            "/api/chat/channels/{channel_id}/files/{file_id}",
            get(download_chat_channel_file_streaming),
        ),
        (
            "/api/chat/channels/{channel_id}/files/{file_id}/{action}",
            post(create_chat_channel_file_link),
        ),
    ]
}

#[derive(Deserialize)]
struct ChatWsQuery {
    protocol: Option<String>,
}

async fn chat_ws(
    State(state): State<AppState>,
    owner: Result<Owner, Response>,
    Query(q): Query<ChatWsQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let owner = owner.ok();
    let chat_server = state.chat_server.clone();
    ws.on_upgrade(move |socket| chat_server.accept(socket, state, q.protocol, owner))
}

fn chat_owner(
    state: &AppState,
    headers: &HeaderMap,
    scope: &super::GrantScope,
) -> ServerResult<Owner> {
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
    if !scope.permits(&owner) || !state.desktop.active(&owner) {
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
    scope: super::GrantScope,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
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
    scope: super::GrantScope,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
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
    scope: super::GrantScope,
    headers: HeaderMap,
    Path((target_id, session_id, file_id)): Path<(String, String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        stream_chat_file(&state, owner, ViewedFile::Session { target_id, session_id, file_id }).await
    }
    .await;
    respond(&state, res)
}

/// The browser cannot set the chat Authorization header on a download. This URL
/// grants access to one file for a short time and requires an active login.
async fn download_chat_file(
    scope: super::GrantScope,
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let res = async {
        let (owner, file) = state
            .file_views
            .open(&token, FileAction::Download)
            .filter(|(owner, _)| scope.permits(owner) && state.is_owner_active(owner))
            .ok_or_else(|| ServerError::unauthorized("This download expired. Download the file again."))?;
        stream_chat_file(&state, owner, file).await
    }
    .await;
    respond(&state, res)
}

async fn stream_chat_file(state: &AppState, owner: Owner, file: ViewedFile) -> ServerResult<Response> {
    match file {
        ViewedFile::Session { target_id, session_id, file_id } => {
            let permit = state.chat_download_limiter.acquire(&owner.user_id)?;
            let ctx = state.resolve(&owner, &target_id).await?;
            let (file, stream) = state
                .files
                .open_read_stream(&ctx, &session_id, &file_id, None)
                .await?;
            if !state.is_owner_active(&owner) {
                return Err(ServerError::unauthorized("Sign-in ended. Connect again."));
            }
            // Keep the permit until the body finishes or the browser cancels.
            let body = Body::from_stream(stream.inspect(move |_| {
                let _ = &permit;
            }));
            Ok(attachment_response(&file, body))
        }
        ViewedFile::Channel { channel_id, file_id } => {
            let (meta, file) = state.chat.open_channel_file(&owner, &channel_id, &file_id).await?;
            let stream = ReaderStream::with_capacity(file, 64 * 1024);
            Ok(attachment_response(&meta, Body::from_stream(stream)))
        }
    }
}

async fn create_chat_session_file_link(
    State(state): State<AppState>,
    scope: super::GrantScope,
    headers: HeaderMap,
    Path((target_id, session_id, file_id, action)): Path<(String, String, String, FileAction)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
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
            action,
        );
        Ok(Json(json!({ "url": url })).into_response())
    }
    .await;
    respond(&state, res)
}

async fn delete_chat_session_file(
    State(state): State<AppState>,
    scope: super::GrantScope,
    headers: HeaderMap,
    Path((target_id, session_id, file_id)): Path<(String, String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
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
    scope: super::GrantScope,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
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
    scope: super::GrantScope,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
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
    scope: super::GrantScope,
    headers: HeaderMap,
    Path((channel_id, file_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
        if !is_uuid_lower(&channel_id) {
            return Err(ServerError::bad_request("Invalid channel."));
        }
        stream_chat_file(&state, owner, ViewedFile::Channel { channel_id, file_id }).await
    }
    .await;
    respond(&state, res)
}

async fn create_chat_channel_file_link(
    State(state): State<AppState>,
    scope: super::GrantScope,
    headers: HeaderMap,
    Path((channel_id, file_id, action)): Path<(String, String, FileAction)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = chat_owner(&state, &headers, &scope)?;
        if !is_uuid_lower(&channel_id) {
            return Err(ServerError::bad_request("Invalid channel."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        let url = state
            .file_views
            .url(&owner, &ViewedFile::Channel { channel_id, file_id }, action);
        Ok(Json(json!({ "url": url })).into_response())
    }
    .await;
    respond(&state, res)
}

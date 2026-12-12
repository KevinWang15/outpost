//! Session, directory, provider, proxy, streaming session file, file-preview, and terminal WS routes.

use crate::activity_bus::LogInput;
use crate::app::{respond, AppState};
use crate::error::{ServerError, ServerResult};
use crate::sessions::{
    describe_session_changes, issue_terminal_launch, log_session_created, session_creation_key,
};
use crate::signed::{build_file_view_response, encode_rfc5987_filename, FileAction, ViewedFile};
use crate::terminal::TerminalQuery;
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use outpost_protocol::files::{
    is_session_file_id, is_valid_session_file_name, preview_limit, PreviewKind, SessionFile,
    MAX_SESSION_FILE_BYTES,
};
use outpost_protocol::logs::{LogDetailValue, LogKind};
use outpost_protocol::provider::{is_provider_id, ProviderInput, ProviderView};
use outpost_protocol::proxy::{is_proxy_id, ProxyInput, ProxyTestResult, ProxyView};
use outpost_protocol::session::{
    DirectorySuggestions, Session, SessionInput, SessionTodo, SessionTodoInput, SessionUpdate,
};
use outpost_protocol::validate::is_uuid_lower;
use serde::Deserialize;
use serde_json::{json, Value};

pub fn router() -> Router<AppState> {
    Router::new()
        // Sessions
        .route(
            "/api/targets/{target_id}/sessions",
            get(list_sessions).post(create_session_route),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}",
            get(get_session)
                .patch(update_session_route)
                .delete(delete_session_route),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/switch",
            post(switch_session_route),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/conversations",
            post(new_conversation_route),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/terminate",
            post(terminate_session_route),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/acknowledge",
            post(acknowledge_session_route),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/connect",
            post(connect_session_route),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/todo",
            get(get_session_todo_route).put(put_session_todo_route),
        )
        .route("/api/targets/{target_id}/directories", get(list_directories))
        // Streaming session files and bounded previews
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/files",
            get(list_session_files)
                .post(upload_session_file_streaming)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/files/{file_id}",
            get(download_session_file_streaming).delete(remove_session_file),
        )
        .route(
            "/api/targets/{target_id}/sessions/{session_id}/files/{file_id}/view",
            post(create_file_view_url),
        )
        .route("/api/file-views/{token}", get(serve_file_view))
        // Providers
        .route(
            "/api/targets/{target_id}/providers",
            get(list_providers).post(create_provider),
        )
        .route(
            "/api/targets/{target_id}/providers/{provider_id}",
            put(update_provider).delete(delete_provider),
        )
        // Proxies
        .route(
            "/api/targets/{target_id}/proxies",
            get(list_proxies).post(create_proxy),
        )
        .route(
            "/api/targets/{target_id}/proxies/{proxy_id}",
            put(update_proxy).delete(delete_proxy),
        )
        .route(
            "/api/targets/{target_id}/proxies/{proxy_id}/test",
            post(test_proxy),
        )
        // Terminal WebSocket
        .route("/api/terminal", get(terminal_ws))
}

async fn list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.context(&headers, &target_id).await?;
        let (mut sessions, counts) = tokio::try_join!(
            state.sessions.list(&ctx, None),
            state.deployment.db.pending_prompt_counts(
                ctx.owner.user_id.clone(),
                Some(ctx.target.id().to_owned()),
            ),
        )?;
        for session in &mut sessions {
            if let Some(&count) = counts.get(&(ctx.target.id().to_owned(), session.id.clone())) {
                session.pending_prompts = count;
            }
        }
        Ok(Json(json!({ "sessions": sessions })))
    }
    .await;
    respond(&state, res)
}

async fn create_session_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target_id): Path<String>,
    Json(input): Json<SessionInput>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<Session>)> = async {
        let ctx = state.context(&headers, &target_id).await?;
        if !state.is_owner_active(&ctx.owner) {
            return Err(ServerError::unauthorized(
                "Sign in again to create a session.",
            ));
        }
        let fork_source = if let Some(ref f) = input.fork {
            Some(state.sessions.get(&ctx, &f.session, None).await?)
        } else {
            None
        };
        let fork_branch = input.fork.as_ref().and_then(|f| f.branch.clone());
        let session = state.sessions.create(&ctx, &input, None).await?;
        log_session_created(
            &state.activity,
            &ctx,
            &session,
            fork_source.as_ref(),
            fork_branch.as_deref(),
            None,
        );
        Ok((StatusCode::CREATED, Json(session)))
    }
    .await;
    respond(&state, res)
}

pub async fn create_session_with_idempotency(
    state: &AppState,
    ctx: &crate::sessions::TargetContext,
    input: &SessionInput,
    request_id: Option<&str>,
    started_by: Option<&str>,
) -> ServerResult<Session> {
    if !state.is_owner_active(&ctx.owner) {
        return Err(ServerError::unauthorized(
            "Sign in again to create a session.",
        ));
    }
    let fork_source = if let Some(ref f) = input.fork {
        Some(state.sessions.get(ctx, &f.session, None).await?)
    } else {
        None
    };
    let key = request_id
        .map(|rid| session_creation_key(&state.deployment.secret, &ctx.owner.user_id, ctx.target.id(), rid));
    let session = state.sessions.create(ctx, input, key.as_deref()).await?;
    log_session_created(
        &state.activity,
        ctx,
        &session,
        fork_source.as_ref(),
        input.fork.as_ref().and_then(|f| f.branch.as_deref()),
        started_by,
    );
    Ok(session)
}

async fn get_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<Session>> = async {
        let ctx = state.context(&headers, &target_id).await?;
        let (mut session, pending_prompts) = tokio::try_join!(
            state.sessions.get(&ctx, &session_id, None),
            state.deployment.db.pending_prompt_count(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                session_id.clone(),
            ),
        )?;
        session.pending_prompts = pending_prompts;
        Ok(Json(session))
    }
    .await;
    respond(&state, res)
}

async fn update_session_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    Json(update): Json<SessionUpdate>,
) -> Response {
    let res: ServerResult<Json<Session>> = async {
        let ctx = state.context(&headers, &target_id).await?;
        let session = state.sessions.update(&ctx, &session_id, &update).await?;
        let changed = describe_session_changes(&update);
        if !changed.is_empty() {
            let joined = changed.join(", ");
            state.activity.record(
                &ctx.owner,
                LogInput::info(
                    LogKind::Session,
                    "edited",
                    format!("{} was edited: {joined}", session.name),
                )
                .machine(ctx.target.id(), ctx.target.name())
                .session(&session.id, &session.name)
                .detail("changed", LogDetailValue::String(joined)),
            );
        }
        Ok(Json(session))
    }
    .await;
    respond(&state, res)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SwitchBody {
    conversation: String,
    #[serde(default)]
    reclaim: bool,
}

async fn switch_session_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    Json(body): Json<SwitchBody>,
) -> Response {
    let res: ServerResult<Json<Session>> = async {
        if body.conversation.is_empty() || body.conversation.len() > 128 {
            return Err(ServerError::bad_request("Invalid conversation ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        let session = state
            .sessions
            .switch(&ctx, &session_id, &body.conversation, body.reclaim)
            .await?;
        let mut log = LogInput::info(
            LogKind::Session,
            "resumed",
            format!("{} will continue an earlier conversation", session.name),
        )
        .machine(ctx.target.id(), ctx.target.name())
        .session(&session.id, &session.name)
        .detail("conversation", LogDetailValue::String(body.conversation));
        if body.reclaim {
            log = log.detail("reclaim", LogDetailValue::Bool(true));
        }
        state.activity.record(&ctx.owner, log);
        Ok(Json(session))
    }
    .await;
    respond(&state, res)
}

async fn new_conversation_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let res: ServerResult<Json<Session>> = async {
        if !body.is_empty() {
            let v: Value = serde_json::from_slice(&body)?;
            if v.as_object().is_none_or(|o| !o.is_empty()) {
                return Err(ServerError::bad_request("Expected empty JSON object."));
            }
        }
        let ctx = state.context(&headers, &target_id).await?;
        let session = state.sessions.new_conversation(&ctx, &session_id).await?;
        let mut log = LogInput::info(
            LogKind::Session,
            "edited",
            format!("{} started a new conversation", session.name),
        )
        .machine(ctx.target.id(), ctx.target.name())
        .session(&session.id, &session.name);
        if let Some(ref c) = session.conversation {
            log = log.detail("conversation", LogDetailValue::String(c.clone()));
        }
        state.activity.record(&ctx.owner, log);
        Ok(Json(session))
    }
    .await;
    respond(&state, res)
}

async fn delete_session_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        let ctx = state.context(&headers, &target_id).await?;
        let existing = state.sessions.get(&ctx, &session_id, None).await.ok();
        state.sessions.remove(&ctx, &session_id).await?;
        let _ = state
            .deployment
            .db
            .delete_session_todo(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                session_id.clone(),
            )
            .await;
        state
            .broker
            .close_target(&ctx.owner, ctx.target.id(), Some(&session_id));
        state
            .current_hooks()
            .on_session_deleted(
                ctx.owner.clone(),
                ctx.target.id().to_owned(),
                session_id.clone(),
            )
            .await;
        let display_name = existing
            .as_ref()
            .map(|s| s.name.as_str())
            .unwrap_or("A session");
        let ref_name = existing
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| session_id.chars().take(8).collect());
        state.activity.record(
            &ctx.owner,
            LogInput::info(LogKind::Session, "deleted", format!("{display_name} was deleted"))
                .machine(ctx.target.id(), ctx.target.name())
                .session(&session_id, ref_name),
        );
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn terminate_session_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<Session>> = async {
        let ctx = state.context(&headers, &target_id).await?;
        let session = state.sessions.terminate(&ctx, &session_id).await?;
        state
            .broker
            .close_target(&ctx.owner, ctx.target.id(), Some(&session_id));
        Ok(Json(session))
    }
    .await;
    respond(&state, res)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AcknowledgeBody {
    completion_id: String,
}

async fn acknowledge_session_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    Json(body): Json<AcknowledgeBody>,
) -> Response {
    let res: ServerResult<Json<Session>> = async {
        if !outpost_protocol::validate::is_hex_lower(&body.completion_id, 64) {
            return Err(ServerError::bad_request("Invalid completion ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        Ok(Json(
            state
                .sessions
                .acknowledge(&ctx, &session_id, &body.completion_id)
                .await?,
        ))
    }
    .await;
    respond(&state, res)
}

async fn connect_session_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if !body.is_empty() {
            let v: Value = serde_json::from_slice(&body)?;
            if v.as_object().is_none_or(|o| !o.is_empty()) {
                return Err(ServerError::bad_request("Expected empty JSON object."));
            }
        }
        let ctx = state.context(&headers, &target_id).await?;
        let session = state.sessions.get(&ctx, &session_id, None).await?;
        let (launch, _) = issue_terminal_launch(
            &state.tokens,
            |o| state.is_owner_active(o),
            &ctx,
            &session,
        )?;
        Ok(Json(serde_json::to_value(launch)?))
    }
    .await;
    respond(&state, res)
}

async fn get_session_todo_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<SessionTodo>> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        let todo = state
            .deployment
            .db
            .get_session_todo(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                session_id,
            )
            .await?;
        Ok(Json(todo))
    }
    .await;
    respond(&state, res)
}

async fn put_session_todo_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    Json(input): Json<SessionTodoInput>,
) -> Response {
    let res: ServerResult<Json<SessionTodo>> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        let saved = state
            .deployment
            .db
            .put_session_todo(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                session_id.clone(),
                input,
            )
            .await?;
        state.chat.update_session_todo_count(
            &ctx.owner,
            ctx.target.id(),
            &session_id,
            saved.pending_prompt_count(),
        );
        Ok(Json(saved))
    }
    .await;
    respond(&state, res)
}

#[derive(Deserialize)]
struct DirQuery {
    path: String,
}

async fn list_directories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target_id): Path<String>,
    Query(query): Query<DirQuery>,
) -> Response {
    let res: ServerResult<Json<DirectorySuggestions>> = async {
        if query.path.len() > 4096 || query.path.contains('\0') {
            return Err(ServerError::bad_request("Invalid directory path."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        Ok(Json(state.sessions.directories(&ctx, &query.path, None).await?))
    }
    .await;
    respond(&state, res)
}

// ------------------------------------------------------------------------------------------------
// True Streaming Session File Uploads/Downloads (256 MiB at constant <= 4 MiB RAM!) & Views
// ------------------------------------------------------------------------------------------------

async fn list_session_files(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<Vec<SessionFile>>> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        Ok(Json(state.files.list(&ctx, &session_id, None).await?))
    }
    .await;
    respond(&state, res)
}

#[derive(Deserialize)]
struct UploadQuery {
    name: Option<String>,
}

async fn upload_session_file_streaming(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id)): Path<(String, String)>,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Response {
    let res: ServerResult<(StatusCode, Json<SessionFile>)> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        let raw_name = query
            .name
            .or_else(|| {
                headers
                    .get("x-file-name")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        if !is_valid_session_file_name(&raw_name) {
            return Err(ServerError::bad_request("Invalid file name."));
        }
        let size = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| ServerError::bad_request("Content-Length header is required."))?;
        if size > MAX_SESSION_FILE_BYTES {
            return Err(ServerError::payload_too_large(
                "Files must be at most 256 MiB.",
            ));
        }
        let ctx = state.context(&headers, &target_id).await?;
        let data_stream = body.into_data_stream();
        let stored = state
            .files
            .receive_stream(&ctx, &session_id, &raw_name, size, data_stream, None)
            .await?;
        Ok((StatusCode::CREATED, Json(stored)))
    }
    .await;
    respond(&state, res)
}

async fn download_session_file_streaming(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id, file_id)): Path<(String, String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        let (file, stream) = state
            .files
            .open_read_stream(&ctx, &session_id, &file_id, None)
            .await?;
        Ok(attachment_response(&file, Body::from_stream(stream)))
    }
    .await;
    respond(&state, res)
}

pub(super) fn attachment_response(file: &SessionFile, body: Body) -> Response {
    let mut resp = Response::new(body);
    let encoded = encode_rfc5987_filename(&file.name);
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(file.media_type.as_str())
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    if let Ok(v) = HeaderValue::from_str(&file.size.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename*=UTF-8''{encoded}")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

async fn remove_session_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id, file_id)): Path<(String, String, String)>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        state.files.remove(&ctx, &session_id, &file_id).await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn create_file_view_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, session_id, file_id)): Path<(String, String, String)>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session."));
        }
        if !is_session_file_id(&file_id) {
            return Err(ServerError::bad_request("Invalid session file ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        let url = state.file_views.url(
            &ctx.owner,
            &ViewedFile::Session { target_id, session_id, file_id },
            FileAction::View,
        );
        Ok(Json(json!({ "url": url })))
    }
    .await;
    respond(&state, res)
}

async fn serve_file_view(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let res: ServerResult<Response> = async {
        let Some((owner, viewed)) = state.file_views.open(&token, FileAction::View) else {
            return Err(ServerError::unauthorized(
                "This preview expired. Open the file again.",
            ));
        };
        if !state.is_owner_active(&owner) {
            return Err(ServerError::unauthorized(
                "This preview expired. Open the file again.",
            ));
        }
        let _permit = state.preview_limiter.acquire(&owner.user_id)?;
        let limit = preview_limit(PreviewKind::Html);
        let (file, bytes) = match viewed {
            ViewedFile::Channel { channel_id, file_id } => {
                state
                    .current_hooks()
                    .read_channel_file(owner, channel_id, file_id, limit)
                    .await?
            }
            ViewedFile::Session { target_id, session_id, file_id } => {
                let ctx = state.resolve(&owner, &target_id).await?;
                state
                    .files
                    .read_bounded(&ctx, &session_id, &file_id, limit, None)
                    .await?
            }
        };
        build_file_view_response(&file, bytes)
    }
    .await;
    respond(&state, res)
}

// ------------------------------------------------------------------------------------------------
// Providers & Proxies
// ------------------------------------------------------------------------------------------------

async fn list_providers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Vec<ProviderView>>> = async {
        let ctx = state.context(&headers, &target_id).await?;
        Ok(Json(state.sessions.list_providers(&ctx, None).await?))
    }
    .await;
    respond(&state, res)
}

async fn create_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target_id): Path<String>,
    Json(input): Json<ProviderInput>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<ProviderView>)> = async {
        let ctx = state.context(&headers, &target_id).await?;
        let saved = state.sessions.save_provider(&ctx, &input, None).await?;
        Ok((StatusCode::CREATED, Json(saved)))
    }
    .await;
    respond(&state, res)
}

async fn update_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, provider_id)): Path<(String, String)>,
    Json(input): Json<ProviderInput>,
) -> Response {
    let res: ServerResult<Json<ProviderView>> = async {
        if !is_provider_id(&provider_id) {
            return Err(ServerError::bad_request("Invalid provider ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        Ok(Json(
            state
                .sessions
                .save_provider(&ctx, &input, Some(&provider_id))
                .await?,
        ))
    }
    .await;
    respond(&state, res)
}

async fn delete_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, provider_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        if !is_provider_id(&provider_id) {
            return Err(ServerError::bad_request("Invalid provider ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        state.sessions.remove_provider(&ctx, &provider_id).await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn list_proxies(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Vec<ProxyView>>> = async {
        let ctx = state.context(&headers, &target_id).await?;
        Ok(Json(state.sessions.list_proxies(&ctx, None).await?))
    }
    .await;
    respond(&state, res)
}

async fn create_proxy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target_id): Path<String>,
    Json(input): Json<ProxyInput>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<ProxyView>)> = async {
        let ctx = state.context(&headers, &target_id).await?;
        let saved = state.sessions.save_proxy(&ctx, &input, None).await?;
        Ok((StatusCode::CREATED, Json(saved)))
    }
    .await;
    respond(&state, res)
}

async fn update_proxy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, proxy_id)): Path<(String, String)>,
    Json(input): Json<ProxyInput>,
) -> Response {
    let res: ServerResult<Json<ProxyView>> = async {
        if !is_proxy_id(&proxy_id) {
            return Err(ServerError::bad_request("Invalid proxy ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        Ok(Json(
            state.sessions.save_proxy(&ctx, &input, Some(&proxy_id)).await?,
        ))
    }
    .await;
    respond(&state, res)
}

async fn delete_proxy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, proxy_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        if !is_proxy_id(&proxy_id) {
            return Err(ServerError::bad_request("Invalid proxy ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        state.sessions.remove_proxy(&ctx, &proxy_id).await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn test_proxy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((target_id, proxy_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<ProxyTestResult>> = async {
        if !is_proxy_id(&proxy_id) {
            return Err(ServerError::bad_request("Invalid proxy ID."));
        }
        let ctx = state.context(&headers, &target_id).await?;
        Ok(Json(state.sessions.test_proxy(&ctx, &proxy_id).await?))
    }
    .await;
    respond(&state, res)
}

// ------------------------------------------------------------------------------------------------
// Terminal WebSocket
// ------------------------------------------------------------------------------------------------

async fn terminal_ws(
    State(state): State<AppState>,
    Query(query): Query<TerminalQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let broker = state.broker.clone();
    ws.max_message_size(512 * 1024)
        .max_frame_size(512 * 1024)
        .on_upgrade(move |socket| broker.accept(socket, query))
        .into_response()
}

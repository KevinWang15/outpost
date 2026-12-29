//! Outpost Desktop API (`/api/desktop/*`) with PKCE app logins and native Axum SSE (`/api/desktop/events`).
//!
//! Legacy server-side form-helper RPCs (`/api/desktop/session-form/{start-command,source,read}`)
//! are intentionally removed — Outpost Desktop 2.0 validates forms locally via `outpost-protocol`.

use crate::activity_bus::LogInput;
use crate::app::{respond, AppState, ClientIp, WebState};
use crate::auth::Owner;
use crate::error::{ServerError, ServerResult};
use crate::history::EmbeddingConfigInput;
use crate::routes::sessions::create_session_with_idempotency;
use crate::sessions::{
    build_session_form_options, describe_session_changes, desktop_session_view,
    inspect_target_software, issue_terminal_launch,
};
use crate::software::SoftwareSummary;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use crate::gateway::GatewayAccounts;
use outpost_protocol::activity::ActivityState;
use outpost_protocol::auth::{is_valid_desktop_proof, DesktopLaunch, DesktopTarget};
use outpost_protocol::harness::preview_start_command;
use outpost_protocol::logs::{LogDetailValue, LogKind};
use outpost_protocol::provider::{is_provider_id, ProviderInput};
use outpost_protocol::proxy::{is_proxy_id, ProxyInput, ProxyType, DEFAULT_NO_PROXY};
use outpost_protocol::session::{SessionInput, SessionTodo, SessionTodoInput, SessionUpdate};
use outpost_protocol::target::{Installation, InstallationStatus, Target};
use outpost_protocol::template::{SessionTemplate, SessionTemplateInput};
use outpost_protocol::validate::{is_uuid_lower, server_origin};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;

// Sign-in and revocation terminate at the public origin. These routes never
// enter the workspace tunnel.
pub(super) fn account_routes() -> Router<WebState> {
    Router::new()
        .route("/api/desktop/authorizations", post(start_authorization))
        .route(
            "/api/desktop/authorizations/{id}",
            get(describe_authorization).post(approve_authorization),
        )
        .route("/api/desktop/token", post(exchange_token))
        .route("/api/desktop/account", get(describe_account))
        .route("/api/desktop/logout", post(logout_desktop))
}

pub(super) fn workspace_routes() -> super::Routes {
    vec![
        ("/api/desktop/events", get(desktop_events_sse)),
        ("/api/desktop/events/{id}/presented", post(presented)),
        ("/api/desktop/status", get(get_desktop_status)),
        ("/api/desktop/history/retry", post(retry_desktop_history)),
        (
            "/api/desktop/history/config",
            put(update_desktop_history_config),
        ),
        (
            "/api/desktop/history/refresh",
            post(refresh_desktop_history),
        ),
        ("/api/desktop/targets", get(list_desktop_targets)),
        (
            "/api/desktop/templates",
            get(list_desktop_templates).post(create_desktop_template),
        ),
        (
            "/api/desktop/templates/{template_id}",
            axum::routing::patch(update_desktop_template)
                .put(update_desktop_template)
                .delete(delete_desktop_template),
        ),
        (
            "/api/desktop/targets/{target_id}/software",
            get(get_desktop_target_software),
        ),
        (
            "/api/desktop/targets/{target_id}/installations",
            delete(dismiss_desktop_installations),
        ),
        (
            "/api/desktop/targets/{target_id}/session-options",
            get(get_desktop_session_options),
        ),
        (
            "/api/desktop/targets/{target_id}/proxies",
            get(list_desktop_proxies).post(create_desktop_proxy),
        ),
        (
            "/api/desktop/targets/{target_id}/proxies/{proxy_id}",
            put(update_desktop_proxy).delete(delete_desktop_proxy),
        ),
        (
            "/api/desktop/targets/{target_id}/proxies/{proxy_id}/test",
            post(test_desktop_proxy),
        ),
        (
            "/api/desktop/targets/{target_id}/providers",
            get(list_desktop_providers).post(create_desktop_provider),
        ),
        (
            "/api/desktop/targets/{target_id}/providers/{provider_id}",
            put(update_desktop_provider).delete(delete_desktop_provider),
        ),
        (
            "/api/desktop/targets/{target_id}/directories",
            get(list_desktop_directories),
        ),
        (
            "/api/desktop/targets/{target_id}/sessions",
            get(list_desktop_sessions).post(create_desktop_session),
        ),
        (
            "/api/desktop/targets/{target_id}/sessions/{session_id}",
            get(get_desktop_session).patch(update_desktop_session),
        ),
        (
            "/api/desktop/targets/{target_id}/sessions/{session_id}/terminate",
            post(terminate_desktop_session),
        ),
        (
            "/api/desktop/targets/{target_id}/sessions/{session_id}/connect",
            post(connect_desktop_session),
        ),
        (
            "/api/desktop/targets/{target_id}/sessions/{session_id}/todo",
            get(get_desktop_session_todo).put(put_desktop_session_todo),
        ),
    ]
}

// Workspace operations run as the paired owner. Launch grants identify the
// public account and app login the client actually signed in to.
#[derive(Clone)]
pub(crate) struct AppSession {
    pub owner: Owner,
    pub server: String,
    pub account_id: String,
    pub login_id: String,
}

impl axum::extract::FromRequestParts<AppState> for AppSession {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Response> {
        if let Some(session) = parts.extensions.get::<Self>() {
            return Ok(session.clone());
        }
        let owner = state
            .desktop
            .authorize(&parts.headers)
            .map_err(|e| e.into_response_for_mode(state.deployment.mode()))?;
        Ok(Self {
            server: state.deployment.origin_for_request(&parts.headers),
            account_id: owner.user_id.clone(),
            login_id: owner.login_id.clone(),
            owner,
        })
    }
}

fn ensure_app_active(state: &AppState, owner: &Owner) -> ServerResult<()> {
    if !state.desktop.active(owner) {
        return Err(ServerError::unauthorized("App sign-in expired."));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartAuthBody {
    challenge: String,
    state: String,
    account_id: Option<String>,
}

async fn start_authorization(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<StartAuthBody>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if !is_valid_desktop_proof(&body.challenge) || !is_valid_desktop_proof(&body.state) {
            return Err(ServerError::bad_request("Invalid desktop authorization proof."));
        }
        if let Some(ref aid) = body.account_id
            && (aid.is_empty()
                || aid.len() > 128
                || !aid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
        {
            return Err(ServerError::bad_request("Invalid account ID."));
        }
        server_origin(&state.deployment.origin_for_request(&headers))
            .map_err(ServerError::bad_request)?;
        state.desktop_limits.consume(&format!("start:{ip}"), 30)?;
        let auth = state
            .desktop
            .start(body.challenge, body.state, body.account_id)?;
        Ok(Json(serde_json::to_value(auth)?))
    }
    .await;
    state.respond(res)
}

async fn describe_authorization(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let _ = state.deployment.owner_from_headers(&headers).await?;
        state.desktop_limits.consume(&format!("review:{ip}"), 120)?;
        let (expires_at, account_id) = state.desktop.describe(&id)?;
        Ok(Json(json!({ "expiresAt": expires_at, "accountId": account_id })))
    }
    .await;
    state.respond(res)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApproveBody {
    allow: bool,
    account_id: String,
}

async fn approve_authorization(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ApproveBody>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if body.account_id.is_empty() || body.account_id.len() > 128 {
            return Err(ServerError::bad_request("Invalid account ID."));
        }
        let owner = state.deployment.owner_from_headers(&headers).await?;
        if owner.user_id != body.account_id {
            return Err(ServerError::conflict(
                "Your signed-in account changed. Reload this page before connecting the app.",
            ));
        }
        state.desktop_limits.consume(&format!("approve:{ip}"), 60)?;
        let callback = state.desktop.approve(&id, &owner, body.allow)?;
        Ok(Json(json!({ "callback": callback })))
    }
    .await;
    state.respond(res)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeBody {
    code: String,
    verifier: String,
}

async fn exchange_token(
    gateway: Option<Extension<GatewayAccounts>>,
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    Json(body): Json<ExchangeBody>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if !is_valid_desktop_proof(&body.code) || !is_valid_desktop_proof(&body.verifier) {
            return Err(ServerError::bad_request("Invalid authorization code or verifier."));
        }
        state.desktop_limits.consume(&format!("exchange:{ip}"), 60)?;
        let cred = state.desktop.exchange(&body.code, &body.verifier).await?;
        login_response(&cred, &cred.account.id, gateway)
    }
    .await;
    state.respond(res)
}

async fn describe_account(
    State(state): State<WebState>,
    headers: HeaderMap,
    gateway: Option<Extension<GatewayAccounts>>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let owner = state.desktop.authorize(&headers)?;
        let login = state.desktop.describe_login(&owner)?;
        login_response(&login, &login.account.id, gateway)
    }
    .await;
    state.respond(res)
}

async fn logout_desktop(State(state): State<WebState>, headers: HeaderMap) -> Response {
    let res: ServerResult<StatusCode> = async {
        let owner = state.desktop.authorize(&headers)?;
        state.desktop.revoke(&owner).await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    state.respond(res)
}

fn login_response(
    login: &impl serde::Serialize,
    account: &str,
    gateway: Option<Extension<GatewayAccounts>>,
) -> ServerResult<Json<Value>> {
    let mut value = serde_json::to_value(login)?;
    if let Some(Extension(gateway)) = gateway {
        value["gateway"] = gateway.info(Some(account));
    }
    Ok(Json(value))
}

/// Native Axum Server-Sent Events stream for Desktop notifications (replaces `reply.hijack()`).
async fn desktop_events_sse(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
) -> Response {
    if !state.desktop.active(&owner) {
        return ServerError::unauthorized("App sign-in expired.")
            .into_response_for_mode(state.deployment.mode());
    }

    let mut rx = state.activity.subscribe(&owner.user_id);
    let desktop = state.desktop.clone();
    let shutdown = state.shutdown.clone();
    let (tx, event_rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);

    tokio::spawn(async move {
        let _ = tx.send(Ok(Event::default().comment("connected"))).await;
        let mut liveness = tokio::time::interval(Duration::from_secs(25));
        liveness.tick().await;

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = liveness.tick() => {
                    if !desktop.active(&owner) {
                        break;
                    }
                    if tx.send(Ok(Event::default().comment("ping"))).await.is_err() {
                        break;
                    }
                }
                msg = rx.recv() => {
                    match msg {
                        Ok(ev) => {
                            if !desktop.active(&owner) {
                                break;
                            }
                            if ev.kind != LogKind::Agent {
                                continue;
                            }
                            let (Some(machine), Some(session)) = (ev.machine, ev.session) else {
                                continue;
                            };
                            let detail_str = |k: &str| match ev.details.get(k) {
                                Some(LogDetailValue::String(s)) => Some(s.clone()),
                                _ => None,
                            };
                            let sse_ev = match ev.event_type.as_str() {
                                "status" => {
                                    let payload = json!({
                                        "occurrenceId": ev.id,
                                        "blockedKind": detail_str("blockedKind"),
                                        "targetId": machine.id,
                                        "targetName": machine.name,
                                        "sessionId": session.id,
                                        "sessionName": session.name,
                                        "state": detail_str("state").unwrap_or_default(),
                                        "previous": detail_str("previous"),
                                        "detail": detail_str("detail"),
                                        "time": ev.time,
                                    });
                                    Event::default().event("activity").data(payload.to_string())
                                }
                                "alert" => {
                                    let payload = json!({
                                        "alertId": ev.id,
                                        "targetId": machine.id,
                                        "targetName": machine.name,
                                        "sessionId": session.id,
                                        "sessionName": session.name,
                                        "style": detail_str("style").unwrap_or_else(|| "spotlight".into()),
                                        "badge": detail_str("badge"),
                                        "title": detail_str("title").unwrap_or_default(),
                                        "message": detail_str("message").unwrap_or_default(),
                                        "url": detail_str("url"),
                                        "actionLabel": detail_str("actionLabel"),
                                        "time": ev.time,
                                    });
                                    Event::default().event("alert").data(payload.to_string())
                                }
                                _ => continue,
                            };
                            if tx.send(Ok(sse_ev)).await.is_err() {
                                break;
                            }
                        }
                        // A reconnect must take a fresh snapshot after a dropped page.
                        Err(RecvError::Lagged(_)) => break,
                        Err(RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    let stream = tokio_stream::wrappers::ReceiverStream::new(event_rx);
    let mut resp = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(25)).text("ping"))
        .into_response();
    resp.headers_mut()
        .insert("x-accel-buffering", axum::http::HeaderValue::from_static("no"));
    resp
}

async fn presented(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(id): Path<String>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        if !outpost_protocol::validate::is_base64url_43(&id) {
            return Err(ServerError::bad_request("Invalid occurrence ID."));
        }
        state.activity.presented(owner, id).await?;
        Ok(StatusCode::NO_CONTENT)
    }.await;
    respond(&state, res)
}

async fn list_desktop_targets(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
) -> Response {
    let res: ServerResult<Json<Vec<DesktopTarget>>> = async {
        let targets = state.deployment.db.list_targets(owner.user_id.clone()).await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(
            targets
                .into_iter()
                .map(|t| DesktopTarget { id: t.id().to_owned(), name: t.name().to_owned() })
                .collect(),
        ))
    }
    .await;
    respond(&state, res)
}

fn target_kind_str(target: &Target) -> &'static str {
    match target {
        Target::Ssh { .. } => "ssh",
        Target::Local { .. } => "local",
        Target::Wsl { .. } => "wsl",
        Target::Outbound { .. } => "outbound",
    }
}

fn active_installations(state: &AppState, owner: &Owner, target_id: &str) -> Vec<Installation> {
    state
        .installations
        .list(owner, target_id)
        .into_iter()
        .filter(|job| matches!(job.status, InstallationStatus::Running | InstallationStatus::Failed))
        .collect()
}

async fn get_desktop_status(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let (targets, history) = tokio::try_join!(
            state.deployment.db.list_targets(owner.user_id.clone()),
            state.history.status(&owner),
        )?;
        ensure_app_active(&state, &owner)?;
        let machines: Vec<Value> = targets
            .into_iter()
            .map(|target| {
                let kind = target_kind_str(&target);
                let connected = if matches!(target, Target::Outbound { .. }) {
                    state.machines.is_connected(&owner.user_id, target.id())
                } else {
                    true
                };
                let cached = state.software.cached_summary(&owner.user_id, target.id());
                let (software, software_stale) = match cached {
                    Some((summary, fresh)) => (Some(summary), connected && !fresh),
                    None => (None, connected),
                };
                let installations = active_installations(&state, &owner, target.id());
                json!({
                    "id": target.id(),
                    "name": target.name(),
                    "kind": kind,
                    "connected": connected,
                    "software": software,
                    "softwareStale": software_stale,
                    "installations": installations,
                })
            })
            .collect();
        Ok(Json(json!({
            "history": history,
            "machines": machines,
        })))
    }
    .await;
    respond(&state, res)
}

#[derive(Deserialize)]
struct DesktopSoftwareQuery {
    #[serde(default)]
    force: bool,
}

async fn get_desktop_target_software(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
    Query(query): Query<DesktopSoftwareQuery>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let summary = if !query.force
            && let Some((cached, true)) = state.software.cached_summary(&owner.user_id, &target_id)
        {
            cached
        } else {
            match inspect_target_software(
                &state.software,
                |o| state.is_owner_active(o),
                &ctx,
                None,
            )
            .await
            {
                Ok(report) => SoftwareSummary::from_report(&report),
                Err(err) if err.status == StatusCode::UNAUTHORIZED => return Err(err),
                Err(err) => SoftwareSummary::from_error(err.message),
            }
        };
        ensure_app_active(&state, &owner)?;
        let installations = active_installations(&state, &owner, &target_id);
        Ok(Json(json!({
            "software": summary,
            "installations": installations,
        })))
    }
    .await;
    respond(&state, res)
}

async fn dismiss_desktop_installations(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        let _ctx = state.resolve(&owner, &target_id).await?;
        state.installations.dismiss(&owner, &target_id, None).await?;
        ensure_app_active(&state, &owner)?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn retry_desktop_history(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let status = state.history.retry_embeddings(&owner).await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(serde_json::to_value(status)?))
    }
    .await;
    respond(&state, res)
}

async fn update_desktop_history_config(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Json(input): Json<EmbeddingConfigInput>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let status = state.history.update_embedding_config(&owner, input).await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(serde_json::to_value(status)?))
    }
    .await;
    respond(&state, res)
}

async fn refresh_desktop_history(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let status = state.history.refresh_status(&owner).await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(serde_json::to_value(status)?))
    }
    .await;
    respond(&state, res)
}

async fn get_desktop_session_options(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        state
            .installations
            .wait_for_core(&ctx.owner, ctx.target.id(), None)
            .await?;
        let opts = build_session_form_options(
            &state.software,
            &state.sessions,
            |o| state.is_owner_active(o),
            &ctx,
            None,
        )
        .await?;
        ensure_app_active(&state, &owner)?;
        let broken_tools = state
            .software
            .cached_summary(&owner.user_id, &target_id)
            .map(|(s, _)| s.broken_tools)
            .unwrap_or_default();
        let installations = active_installations(&state, &owner, &target_id);
        Ok(Json(json!({
            "tools": opts.tools,
            "missing": opts.missing.into_iter().map(|s| s.label()).collect::<Vec<_>>(),
            "proxies": opts.proxies,
            "providers": opts.providers,
            "brokenTools": broken_tools,
            "installations": installations,
        })))
    }
    .await;
    respond(&state, res)
}

async fn list_desktop_proxies(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let proxies = state.sessions.list_proxies(&ctx, None).await?;
        ensure_app_active(&state, &owner)?;
        let items: Vec<Value> = proxies
            .into_iter()
            .map(|p| {
                let scheme = match (p.kind, p.tls) {
                    (ProxyType::Socks5, _) => "socks5",
                    (ProxyType::Http, true) => "https",
                    (ProxyType::Http, false) => "http",
                };
                let summary = format!("{scheme}://{}:{}", p.host, p.port);
                let mut v = serde_json::to_value(&p).unwrap_or_default();
                if let Some(o) = v.as_object_mut() {
                    o.insert("summary".into(), Value::String(summary));
                }
                v
            })
            .collect();
        Ok(Json(json!({
            "proxies": items,
            "defaults": {
                "noProxy": DEFAULT_NO_PROXY,
                "ports": {
                    "http": ProxyType::Http.default_port(),
                    "socks5": ProxyType::Socks5.default_port(),
                },
            },
        })))
    }
    .await;
    respond(&state, res)
}

async fn create_desktop_proxy(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
    Json(input): Json<ProxyInput>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<Value>)> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let saved = state.sessions.save_proxy(&ctx, &input, None).await?;
        ensure_app_active(&state, &owner)?;
        Ok((StatusCode::CREATED, Json(serde_json::to_value(saved)?)))
    }
    .await;
    respond(&state, res)
}

async fn update_desktop_proxy(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, proxy_id)): Path<(String, String)>,
    Json(input): Json<ProxyInput>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if !is_proxy_id(&proxy_id) {
            return Err(ServerError::bad_request("Invalid proxy ID."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        let saved = state.sessions.save_proxy(&ctx, &input, Some(&proxy_id)).await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(serde_json::to_value(saved)?))
    }
    .await;
    respond(&state, res)
}

async fn delete_desktop_proxy(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, proxy_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        if !is_proxy_id(&proxy_id) {
            return Err(ServerError::bad_request("Invalid proxy ID."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        state.sessions.remove_proxy(&ctx, &proxy_id).await?;
        ensure_app_active(&state, &owner)?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn test_desktop_proxy(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, proxy_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if !is_proxy_id(&proxy_id) {
            return Err(ServerError::bad_request("Invalid proxy ID."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        let result = state.sessions.test_proxy(&ctx, &proxy_id).await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(json!({
            "url": result.url,
            "milliseconds": result.milliseconds,
            "message": format!("Connected to {} in {} ms.", result.url, result.milliseconds),
        })))
    }
    .await;
    respond(&state, res)
}

async fn list_desktop_providers(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let providers = state.sessions.list_providers(&ctx, None).await?;
        ensure_app_active(&state, &owner)?;
        let items: Vec<Value> = providers
            .into_iter()
            .map(|p| {
                let summary = format!("{} · {}", p.api.label(), p.base_url);
                let mut v = serde_json::to_value(&p).unwrap_or_default();
                if let Some(o) = v.as_object_mut() {
                    o.insert("summary".into(), Value::String(summary));
                }
                v
            })
            .collect();
        Ok(Json(json!({ "providers": items })))
    }
    .await;
    respond(&state, res)
}

async fn create_desktop_provider(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
    Json(input): Json<ProviderInput>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<Value>)> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let saved = state.sessions.save_provider(&ctx, &input, None).await?;
        ensure_app_active(&state, &owner)?;
        Ok((StatusCode::CREATED, Json(serde_json::to_value(saved)?)))
    }
    .await;
    respond(&state, res)
}

async fn update_desktop_provider(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, provider_id)): Path<(String, String)>,
    Json(input): Json<ProviderInput>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if !is_provider_id(&provider_id) {
            return Err(ServerError::bad_request("Invalid provider ID."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        let saved = state
            .sessions
            .save_provider(&ctx, &input, Some(&provider_id))
            .await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(serde_json::to_value(saved)?))
    }
    .await;
    respond(&state, res)
}

async fn delete_desktop_provider(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, provider_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        if !is_provider_id(&provider_id) {
            return Err(ServerError::bad_request("Invalid provider ID."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        state.sessions.remove_provider(&ctx, &provider_id).await?;
        ensure_app_active(&state, &owner)?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

#[derive(Deserialize)]
struct DirQuery {
    path: String,
}

async fn list_desktop_directories(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
    Query(query): Query<DirQuery>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if query.path.len() > 4096 || query.path.contains('\0') {
            return Err(ServerError::bad_request("Invalid directory path."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        let dirs = state.sessions.directories(&ctx, &query.path, None).await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(serde_json::to_value(dirs)?))
    }
    .await;
    respond(&state, res)
}

async fn list_desktop_sessions(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let (mut sessions, counts) = tokio::try_join!(
            state.sessions.list(&ctx, None),
            state.deployment.db.pending_prompt_counts(
                ctx.owner.user_id.clone(),
                Some(ctx.target.id().to_owned()),
            ),
        )?;
        ensure_app_active(&state, &owner)?;
        for session in &mut sessions {
            if let Some(&count) = counts.get(&(ctx.target.id().to_owned(), session.id.clone())) {
                session.pending_prompts = count;
            }
        }
        let views: Vec<_> = sessions
            .iter()
            .map(|s| desktop_session_view(s, &ctx.target))
            .collect();
        Ok(Json(serde_json::to_value(views)?))
    }
    .await;
    respond(&state, res)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DesktopCreateSessionBody {
    request_id: String,
    input: SessionInput,
}

async fn create_desktop_session(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(target_id): Path<String>,
    Json(body): Json<DesktopCreateSessionBody>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<Value>)> = async {
        if !is_uuid_lower(&body.request_id) {
            return Err(ServerError::bad_request("Invalid requestId."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        let created = create_session_with_idempotency(
            &state,
            &ctx,
            &body.input,
            Some(&body.request_id),
            None,
        )
        .await?;
        ensure_app_active(&state, &owner)?;
        Ok((
            StatusCode::CREATED,
            Json(serde_json::to_value(desktop_session_view(&created, &ctx.target))?),
        ))
    }
    .await;
    respond(&state, res)
}

async fn get_desktop_session(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let (mut session, pending_prompts) = tokio::try_join!(
            state.sessions.get(&ctx, &session_id, None),
            state.deployment.db.pending_prompt_count(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                session_id.clone(),
            ),
        )?;
        ensure_app_active(&state, &owner)?;
        session.pending_prompts = pending_prompts;
        let mut conversations: BTreeMap<String, String> = BTreeMap::new();
        for item in &session.conversations {
            if item.moved_to.is_none() {
                conversations.insert(item.tool.as_str().to_owned(), item.id.clone());
            }
        }
        conversations.insert(
            session.tool.as_str().to_owned(),
            session.conversation.clone().unwrap_or_default(),
        );
        let mut remembered: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for item in session.conversations.iter().rev() {
            remembered
                .entry(item.tool.as_str().to_owned())
                .or_default()
                .push(item.id.clone());
        }
        Ok(Json(json!({
            "session": session,
            "conversations": conversations,
            "remembered": remembered,
        })))
    }
    .await;
    respond(&state, res)
}

async fn update_desktop_session(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, session_id)): Path<(String, String)>,
    Json(update): Json<SessionUpdate>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let restart_needed = update.tool.is_set()
            || update.root_dir.is_set()
            || update.conversation.is_set()
            || update.instructions.is_set()
            || update.model.is_set()
            || update.context_window.is_set()
            || update.reasoning_effort.is_set()
            || update.mode.is_set()
            || update.mcp_servers.is_set()
            || update.args.is_set()
            || update.env.is_set()
            || update.proxy.is_set()
            || update.provider.is_set();
        let saved = state.sessions.update(&ctx, &session_id, &update).await?;
        ensure_app_active(&state, &owner)?;
        let changed = describe_session_changes(&update);
        if !changed.is_empty() {
            let joined = changed.join(", ");
            state.activity.record(
                &ctx.owner,
                LogInput::info(
                    LogKind::Session,
                    "edited",
                    format!("{} was edited: {joined}", saved.name),
                )
                .machine(ctx.target.id(), ctx.target.name())
                .session(&saved.id, &saved.name)
                .detail("changed", LogDetailValue::String(joined)),
            );
        }
        let preview = preview_start_command(
            saved.tool,
            saved.config.launch.instructions.as_deref(),
            saved.config.launch.model.as_deref(),
            saved.config.launch.context_window,
            saved.config.launch.reasoning_effort.as_deref(),
            &saved.config.launch.args,
            saved.conversation.as_deref(),
        );
        let working = matches!(
            saved.activity.state,
            ActivityState::Working | ActivityState::Waiting
        );
        Ok(Json(json!({
            "name": saved.name,
            "tool": saved.tool,
            "toolLabel": saved.tool.label(),
            "rootDir": saved.root_dir,
            "restart": restart_needed && saved.driver.is_some(),
            "command": preview.command,
            "working": working,
        })))
    }
    .await;
    respond(&state, res)
}

async fn terminate_desktop_session(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let sess = state.sessions.terminate(&ctx, &session_id).await?;
        ensure_app_active(&state, &owner)?;
        state
            .broker
            .close_target(&ctx.owner, ctx.target.id(), Some(&session_id));
        Ok(Json(serde_json::to_value(sess)?))
    }
    .await;
    respond(&state, res)
}

async fn connect_desktop_session(
    State(state): State<AppState>,
    AppSession {
        owner,
        server,
        account_id,
        login_id,
    }: AppSession,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<DesktopLaunch>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let (session, pending_prompts) = tokio::try_join!(
            state.sessions.get(&ctx, &session_id, None),
            state.deployment.db.pending_prompt_count(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                session_id.clone(),
            ),
        )?;
        let (launch, title) = issue_terminal_launch(
            &state.tokens,
            |o| state.is_owner_active(o),
            &ctx,
            &session,
        )?;
        ensure_app_active(&state, &owner)?;
        let server = server_origin(&server).map_err(ServerError::bad_request)?;
        Ok(Json(DesktopLaunch {
            server,
            account_id,
            target_id: ctx.target.id().to_owned(),
            session_id,
            login_id,
            token: launch.token,
            title,
            pending_prompts,
        }))
    }
    .await;
    respond(&state, res)
}

async fn get_desktop_session_todo(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, session_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Json<SessionTodo>> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session ID."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        let todo = state
            .deployment
            .db
            .get_session_todo(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                session_id,
            )
            .await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(todo))
    }
    .await;
    respond(&state, res)
}

async fn put_desktop_session_todo(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path((target_id, session_id)): Path<(String, String)>,
    Json(input): Json<SessionTodoInput>,
) -> Response {
    let res: ServerResult<Json<SessionTodo>> = async {
        if !is_uuid_lower(&session_id) {
            return Err(ServerError::bad_request("Invalid session ID."));
        }
        let ctx = state.resolve(&owner, &target_id).await?;
        ensure_app_active(&state, &owner)?;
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

async fn list_desktop_templates(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let templates = state
            .deployment
            .db
            .list_session_templates(owner.user_id.clone())
            .await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(json!({ "templates": templates })))
    }
    .await;
    respond(&state, res)
}

async fn create_desktop_template(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Json(input): Json<SessionTemplateInput>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<SessionTemplate>)> = async {
        ensure_app_active(&state, &owner)?;
        let saved = state
            .deployment
            .db
            .create_session_template(owner.user_id.clone(), input)
            .await?;
        ensure_app_active(&state, &owner)?;
        Ok((StatusCode::CREATED, Json(saved)))
    }
    .await;
    respond(&state, res)
}

async fn update_desktop_template(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(template_id): Path<String>,
    Json(input): Json<SessionTemplateInput>,
) -> Response {
    let res: ServerResult<Json<SessionTemplate>> = async {
        if !is_uuid_lower(&template_id) {
            return Err(ServerError::not_found("Template not found."));
        }
        ensure_app_active(&state, &owner)?;
        let saved = state
            .deployment
            .db
            .update_session_template(owner.user_id.clone(), template_id, input)
            .await?;
        ensure_app_active(&state, &owner)?;
        Ok(Json(saved))
    }
    .await;
    respond(&state, res)
}

async fn delete_desktop_template(
    State(state): State<AppState>,
    AppSession { owner, .. }: AppSession,
    Path(template_id): Path<String>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        if !is_uuid_lower(&template_id) {
            return Err(ServerError::not_found("Template not found."));
        }
        ensure_app_active(&state, &owner)?;
        state
            .deployment
            .db
            .delete_session_template(owner.user_id.clone(), template_id)
            .await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

//! Central `AppState`, `AppOptions`, request-guard middleware (Host/Origin/CSRF/CSP/5xx redaction),
//! static frontend asset serving (`rust-embed` + `--client-dir` override + `pages.json` SPA fallback).

use crate::account_mail::AccountMailQueue;
use crate::activity_bus::ActivityBus;
use crate::auth::{Deployment, DesktopAccess, Owner};
use crate::chat::{is_chat_agent_tool, ChatHub, ChatServer};
use crate::error::{ServerError, ServerResult};
use crate::history::{is_history_tool, HistoryHub, HistoryHubOptions};
use crate::installations::Installations;
use crate::logs::{MachineEventLog, Webhooks};
use crate::loopback::TrustProxy;
use crate::machine_assets::MachineAssets;
use crate::machines::{AgentHandler, Machines};
use crate::rate_limit::{RateLimit, TransferLimiter};
use crate::sessions::{resolve_target, SessionClient, SessionFileClient, TargetContext};
use crate::signed::{ConnectTokens, FileViews};
use crate::software::SoftwareClient;
use crate::terminal::TerminalBroker;
use axum::body::Body;
use axum::extract::{ConnectInfo, FromRef, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::future::BoxFuture;
use outpost_protocol::files::SessionFile;
use outpost_protocol::machine::AgentCall;
use outpost_protocol::osc::is_standalone_agent_tool;
use outpost_protocol::pages::is_spa_page_path;
use outpost_protocol::target::{DeploymentMode, Target};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Hook for Phase 6 extensions (ChatHub, HistoryHub, MachineEventLog) to plug into `AppState`
/// without circular dependencies.
pub trait ServerHooks: Send + Sync {
    fn on_target_removed(&self, owner: Owner, target_id: String) -> BoxFuture<'static, ()> {
        let _ = (owner, target_id);
        Box::pin(async {})
    }

    fn on_session_deleted(
        &self,
        owner: Owner,
        target_id: String,
        session_id: String,
    ) -> BoxFuture<'static, ()> {
        let _ = (owner, target_id, session_id);
        Box::pin(async {})
    }

    fn on_owner_active(&self, _owner: &Owner) {}

    fn on_machine_events(&self, _owner: Owner, _target_id: String) {}

    fn on_agent_call(
        &self,
        _owner: Owner,
        _target_id: String,
        call: AgentCall,
    ) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async move {
            if call.session.is_none() && !is_standalone_agent_tool(&call.tool) {
                return Err("This tool requires a managed Outpost session.".into());
            }
            Err(format!("Tool {} is not enabled on this server.", call.tool))
        })
    }

    fn read_channel_file(
        &self,
        _owner: Owner,
        _channel_id: String,
        _file_id: String,
        _limit: u64,
    ) -> BoxFuture<'static, ServerResult<(SessionFile, Vec<u8>)>> {
        Box::pin(async { Err(ServerError::not_found("Channel file not found.")) })
    }
}

pub struct DefaultServerHooks;
impl ServerHooks for DefaultServerHooks {}

struct IntegratedHooks {
    chat: Arc<ChatHub>,
    history: Arc<HistoryHub>,
    machine_logs: Arc<MachineEventLog>,
}

impl ServerHooks for IntegratedHooks {
    fn on_target_removed(&self, owner: Owner, target_id: String) -> BoxFuture<'static, ()> {
        let chat = self.chat.clone();
        let history = self.history.clone();
        let mlogs = self.machine_logs.clone();
        Box::pin(async move {
            chat.target_deleted(&owner, &target_id).await;
            history.forget_target(&owner, &target_id);
            mlogs.forget_target(&owner, &target_id).await;
        })
    }

    fn on_session_deleted(
        &self,
        owner: Owner,
        target_id: String,
        session_id: String,
    ) -> BoxFuture<'static, ()> {
        let chat = self.chat.clone();
        Box::pin(async move {
            chat.session_deleted(
                &owner,
                &outpost_protocol::chat::SessionRef { target_id, session_id },
            )
            .await;
        })
    }

    fn on_owner_active(&self, owner: &Owner) {
        self.history.watch(owner);
    }

    fn on_machine_events(&self, owner: Owner, target_id: String) {
        self.machine_logs.read(owner, target_id);
    }

    fn on_agent_call(
        &self,
        owner: Owner,
        target_id: String,
        call: AgentCall,
    ) -> BoxFuture<'static, Result<Value, String>> {
        let chat = self.chat.clone();
        let history = self.history.clone();
        Box::pin(async move {
            if call.session.is_none() && !is_standalone_agent_tool(&call.tool) {
                return Err("This tool requires a managed Outpost session.".into());
            }
            if is_history_tool(&call.tool) {
                return history
                    .call(&owner, &call.tool, call.arguments)
                    .await
                    .map_err(|e| e.message);
            }
            if is_chat_agent_tool(&call.tool) {
                let caller = call
                    .session
                    .map(|session_id| outpost_protocol::chat::SessionRef { target_id, session_id });
                return chat
                    .call_agent_tool(&owner, caller.as_ref(), &call.tool, call.arguments)
                    .await;
            }
            Err(format!("Unknown Outpost tool: {}", call.tool))
        })
    }

    fn read_channel_file(
        &self,
        owner: Owner,
        channel_id: String,
        file_id: String,
        limit: u64,
    ) -> BoxFuture<'static, ServerResult<(SessionFile, Vec<u8>)>> {
        let chat = self.chat.clone();
        Box::pin(async move {
            chat.read_channel_file_bounded(&owner, &channel_id, &file_id, limit)
                .await
        })
    }
}

pub struct PendingEnrollment {
    pub owner: Owner,
    pub target_id: String,
    pub expires_ms: i64,
}

#[derive(Clone)]
pub struct AppState {
    pub deployment: Arc<Deployment>,
    pub desktop: Arc<DesktopAccess>,
    pub machines: Arc<Machines>,
    pub assets: Arc<MachineAssets>,
    pub software: Arc<SoftwareClient>,
    pub installations: Arc<Installations>,
    pub sessions: SessionClient,
    pub files: SessionFileClient,
    pub(crate) uploads: Arc<crate::routes::uploads::Uploads>,
    pub tokens: Arc<ConnectTokens>,
    pub file_views: Arc<FileViews>,
    pub broker: Arc<TerminalBroker>,
    pub activity: Arc<ActivityBus>,
    pub webhooks: Arc<Webhooks>,
    pub machine_logs: Arc<MachineEventLog>,
    pub chat: Arc<ChatHub>,
    pub chat_server: Arc<ChatServer>,
    pub history: Arc<HistoryHub>,
    pub(crate) web: WebState,
    pub multiplex_dir: Option<PathBuf>,
    pub enroll_limits: Arc<RateLimit>,
    pub preview_limiter: TransferLimiter,
    pub chat_upload_limiter: TransferLimiter,
    pub chat_download_limiter: TransferLimiter,
    pub pending_enrollments: Arc<Mutex<HashMap<String, PendingEnrollment>>>,
    pub hooks: Arc<Mutex<Arc<dyn ServerHooks>>>,
    pub shutdown: CancellationToken,
}

pub struct AppOptions {
    pub deployment: Arc<Deployment>,
    pub env: HashMap<String, String>,
    pub trust_proxy: TrustProxy,
    pub multiplex: bool,
    pub client_dir: Option<PathBuf>,
    pub start_initial_local_setup: bool,
}

impl AppState {
    pub async fn new(options: AppOptions) -> ServerResult<Self> {
        let deployment = options.deployment;
        let multiplex_dir = if options.multiplex && crate::transport::supports_ssh_multiplexing() {
            let dir = deployment.directory.join("ssh-mux");
            crate::db::ensure_private_dir(&dir)?;
            if crate::transport::can_share(Some(&dir)) {
                Some(dir)
            } else {
                None
            }
        } else {
            None
        };

        let machines = Arc::new(Machines::new(deployment.secret.clone(), Some(options.env.clone())));
        let activity = Arc::new(ActivityBus::new(deployment.db.clone()));
        let assets = Arc::new(MachineAssets::new(deployment.directory.clone(), options.env.clone()));
        let software = Arc::new(SoftwareClient::new(assets.clone(), options.env.clone()));
        let installations = Arc::new(Installations::new(software.clone(), activity.clone()));
        let tokens = Arc::new(ConnectTokens::new(deployment.secret.clone()));
        let file_views = Arc::new(FileViews::new(deployment.secret.clone()));
        let shutdown = CancellationToken::new();

        let web = WebState::new(
            deployment.clone(),
            options.trust_proxy,
            options.client_dir,
            shutdown.clone(),
        );
        let desktop = web.desktop.clone();
        let broker = TerminalBroker::new(
            deployment.clone(),
            desktop.clone(),
            machines.clone(),
            tokens.clone(),
            activity.clone(),
            multiplex_dir.clone(),
        );
        let webhooks = Webhooks::new(deployment.clone(), activity.clone());
        let machine_logs = MachineEventLog::new(
            deployment.clone(),
            machines.clone(),
            activity.clone(),
            multiplex_dir.clone(),
        );
        let chat = ChatHub::new(
            deployment.clone(),
            machines.clone(),
            software.clone(),
            broker.clone(),
            activity.clone(),
            multiplex_dir.clone(),
        );
        let chat_server = ChatServer::new(chat.clone());
        let history = HistoryHub::new(
            deployment.clone(),
            machines.clone(),
            multiplex_dir.clone(),
            HistoryHubOptions {
                background: options.start_initial_local_setup,
                embedder: None,
                reader: None,
            },
        );
        let integrated: Arc<dyn ServerHooks> = Arc::new(IntegratedHooks {
            chat: chat.clone(),
            history: history.clone(),
            machine_logs: machine_logs.clone(),
        });
        let hooks: Arc<Mutex<Arc<dyn ServerHooks>>> = Arc::new(Mutex::new(integrated));

        let hooks_agent = hooks.clone();
        let on_agent: AgentHandler = Arc::new(move |owner, target_id, call| {
            let h = hooks_agent.lock().clone();
            h.on_agent_call(owner, target_id, call)
        });
        let hooks_ev = hooks.clone();
        let on_events = Arc::new(move |owner, target_id| {
            let h = hooks_ev.lock().clone();
            h.on_machine_events(owner, target_id);
        });
        machines.configure(Some(on_agent), Some(on_events));

        let state = Self {
            web,
            deployment,
            desktop,
            machines,
            assets,
            software,
            installations,
            sessions: SessionClient,
            files: SessionFileClient,
            uploads: crate::routes::uploads::Uploads::new(),
            tokens,
            file_views,
            broker,
            activity,
            webhooks,
            machine_logs,
            chat,
            chat_server,
            history,
            multiplex_dir,
            enroll_limits: Arc::new(RateLimit::new()),
            preview_limiter: TransferLimiter::new(
                2,
                4,
                "Too many previews at once. Try again shortly.",
            ),
            chat_upload_limiter: TransferLimiter::new(
                2,
                4,
                "Too many uploads at once. Try again shortly.",
            ),
            chat_download_limiter: TransferLimiter::new(
                2,
                4,
                "Too many file transfers. Try again shortly.",
            ),
            pending_enrollments: Arc::new(Mutex::new(HashMap::new())),
            hooks,
            shutdown,
        };

        state.chat_server.start_liveness_sweep(state.clone());
        if options.start_initial_local_setup {
            state.chat.start();
            state.history.start();
            state.machine_logs.start();
        }

        // Kick off initial setup for unverified seeded local/WSL targets.
        if options.start_initial_local_setup && state.deployment.mode() == DeploymentMode::Local {
            let owner = Owner::local();
            if let Ok(targets) = state.deployment.db.list_targets(owner.user_id.clone()).await {
                for t in targets {
                    if matches!(t, Target::Local { .. } | Target::Wsl { .. })
                        && t.environment().is_none()
                        && let Ok(ctx) = state.resolve(&owner, t.id()).await
                    {
                        let inst = state.installations.clone();
                        let tid = t.id().to_owned();
                        tokio::spawn(async move {
                            if let Err(e) = inst.start(ctx, None).await {
                                tracing::warn!(target = %tid, error = %e, "Initial machine setup failed");
                            }
                        });
                    }
                }
            }
        }

        Ok(state)
    }

    pub fn set_hooks(&self, hooks: Arc<dyn ServerHooks>) {
        *self.hooks.lock() = hooks;
    }

    pub fn current_hooks(&self) -> Arc<dyn ServerHooks> {
        self.hooks.lock().clone()
    }

    pub fn is_owner_active(&self, owner: &Owner) -> bool {
        self.desktop.active(owner)
    }

    pub async fn resolve(&self, owner: &Owner, target_id: &str) -> ServerResult<TargetContext> {
        let ctx = resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            target_id,
        )
        .await?;
        self.current_hooks().on_owner_active(owner);
        Ok(ctx)
    }

    pub async fn close(&self) {
        self.shutdown.cancel();
        self.chat_server.close();
        self.chat.close();
        self.history.close();
        self.machine_logs.close();
        self.webhooks.close();
        self.machines.close();
        self.broker.close();
        self.installations.close().await;
        self.desktop.close();
    }
}

/// Public HTTP services shared with the Gateway. Constructing these must never
/// start a machine, open a history index or grant access to workspace routes.
#[derive(Clone)]
pub(crate) struct WebState {
    pub deployment: Arc<Deployment>,
    trust_proxy: Arc<TrustProxy>,
    client_dir: Option<PathBuf>,
    pub account_mail: AccountMailQueue,
    pub auth_limits: Arc<RateLimit>,
    pub desktop: Arc<DesktopAccess>,
    pub desktop_limits: Arc<RateLimit>,
}

impl WebState {
    pub fn new(
        deployment: Arc<Deployment>,
        trust_proxy: TrustProxy,
        client_dir: Option<PathBuf>,
        shutdown: CancellationToken,
    ) -> Self {
        // Hosted periodic auth cleanup (hourly).
        if deployment.mode() == DeploymentMode::Hosted {
            let db = deployment.db.clone();
            let cancel = shutdown.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
                tick.tick().await;
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = tick.tick() => {
                            let _ = db.cleanup_expired_auth().await;
                        }
                    }
                }
            });
        }

        let account_mail = AccountMailQueue::start(deployment.clone(), shutdown);
        Self {
            desktop: Arc::new(DesktopAccess::new(deployment.clone())),
            desktop_limits: Arc::new(RateLimit::new()),
            deployment,
            trust_proxy: Arc::new(trust_proxy),
            client_dir,
            account_mail,
            auth_limits: Arc::new(RateLimit::new()),
        }
    }

    fn client_ip(&self, peer: Option<SocketAddr>, headers: &HeaderMap) -> IpAddr {
        let ip = peer.map(|s| s.ip()).unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        self.trust_proxy.client_ip(ip, headers)
    }

    pub fn respond<R: IntoResponse>(&self, res: ServerResult<R>) -> Response {
        match res {
            Ok(val) => val.into_response(),
            Err(err) => err.into_response_for_mode(self.deployment.mode()),
        }
    }
}

impl FromRef<AppState> for WebState {
    fn from_ref(state: &AppState) -> Self {
        state.web.clone()
    }
}

/// Extractor yielding the effective client IP (socket peer adjusted by `OUTPOST_TRUST_PROXY`).
/// Works seamlessly both under `into_make_service_with_connect_info` and in unit tests (`127.0.0.1`).
#[derive(Debug, Clone, Copy)]
pub struct ClientIp(pub IpAddr);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp
where
    WebState: FromRef<S>,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<crate::PeerAddr>>()
            .map(|ci| ci.0.0)
            .or_else(|| parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|ci| ci.0));
        Ok(ClientIp(WebState::from_ref(state).client_ip(peer, &parts.headers)))
    }
}

/// Global request guard enforcing loopback/Host/Origin/`OUTPOST_MACHINE_ORIGIN`,
/// `X-Outpost-Request: 1` CSRF protection, security headers, and Hosted CSP.
pub(crate) async fn request_guard(
    State(state): State<WebState>,
    req: Request,
    next: Next,
) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<crate::PeerAddr>>()
        .map(|ci| ci.0.0)
        .or_else(|| req.extensions().get::<ConnectInfo<SocketAddr>>().map(|ci| ci.0));
    let client_ip = state.client_ip(peer, req.headers());
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    if let Some(rejection) = state.deployment.admits(client_ip, &method, &path, req.headers()) {
        return (StatusCode::FORBIDDEN, Json(json!({ "message": rejection }))).into_response();
    }

    if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS)
        && req.headers().get("x-outpost-request").and_then(|v| v.to_str().ok()) != Some("1")
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "message": "Missing request header" })),
        )
            .into_response();
    }

    let origin = state.deployment.origin_for_request(req.headers());
    let mut resp = next.run(req).await;

    let headers = resp.headers_mut();
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    if !headers.contains_key("x-frame-options") {
        headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    }
    if state.deployment.mode() == DeploymentMode::Hosted
        && !headers.contains_key(header::CONTENT_SECURITY_POLICY)
    {
        let ws_origin = if let Some(rest) = origin.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = origin.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            origin.clone()
        };
        let csp = format!(
            "default-src 'self'; connect-src 'self' {ws_origin}; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'"
        );
        if let Ok(v) = HeaderValue::from_str(&csp) {
            headers.insert(header::CONTENT_SECURITY_POLICY, v);
        }
    }

    resp
}

/// Convert a `ServerResult<R>` into an Axum `Response` respecting Hosted 5xx redaction.
pub fn respond<R: IntoResponse>(state: &AppState, res: ServerResult<R>) -> Response {
    state.web.respond(res)
}

// ------------------------------------------------------------------------------------------------
// Static frontend SPA asset serving (`--client-dir` override OR `rust-embed` release assets)
// ------------------------------------------------------------------------------------------------

#[cfg(feature = "embed-client")]
#[derive(rust_embed::RustEmbed)]
#[folder = "../../dist/client"]
struct EmbeddedClientAssets;

// Apply the same containment check to the SPA entry point and named assets.
async fn read_client_asset(root: &Path, rel: &str) -> Option<Vec<u8>> {
    let file = root.join(rel).canonicalize().ok()?;
    if !file.starts_with(root.canonicalize().ok()?) || !file.is_file() {
        return None;
    }
    tokio::fs::read(file).await.ok()
}

pub(crate) async fn serve_frontend_fallback(
    State(state): State<WebState>,
    method: Method,
    req: Request,
) -> Response {
    if !matches!(method, Method::GET | Method::HEAD) {
        return (StatusCode::NOT_FOUND, Json(json!({ "message": "Not found" }))).into_response();
    }
    let raw_path = req.uri().path();
    let rel = raw_path.trim_start_matches('/');

    // 1) Serve from explicit `--client-dir` on disk if configured.
    if let Some(ref root) = state.client_dir {
        if !rel.is_empty() && !rel.contains("..") && !rel.contains('\\')
            && let Some(bytes) = read_client_asset(root, rel).await
        {
            return static_asset_response(rel, bytes);
        }
        if is_spa_page_path(raw_path)
            && let Some(html) = read_client_asset(root, "index.html").await
        {
            return html_response(html);
        }
        return (StatusCode::NOT_FOUND, Json(json!({ "message": "Not found" }))).into_response();
    }

    // 2) Serve embedded `dist/client/` when built with `--features embed-client`.
    #[cfg(feature = "embed-client")]
    {
        if !rel.is_empty()
            && let Some(asset) = EmbeddedClientAssets::get(rel)
        {
            return static_asset_response(rel, asset.data.into_owned());
        }
        if is_spa_page_path(raw_path)
            && let Some(index) = EmbeddedClientAssets::get("index.html")
        {
            return html_response(index.data.into_owned());
        }
    }

    (StatusCode::NOT_FOUND, Json(json!({ "message": "Not found" }))).into_response()
}

fn static_asset_response(rel_path: &str, bytes: Vec<u8>) -> Response {
    let mime = mime_guess::from_path(Path::new(rel_path)).first_or_octet_stream();
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(v) = HeaderValue::from_str(mime.as_ref()) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    if rel_path.starts_with("assets/") {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    resp
}

fn html_response(bytes: Vec<u8>) -> Response {
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp
}

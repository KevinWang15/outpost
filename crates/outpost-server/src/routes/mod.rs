//! Axum router composition assembling all Phase 5 HTTP & WebSocket routes, request-guard
//! middleware, and static SPA fallback.

pub mod auth;
pub mod chat;
pub mod desktop;
mod download;
pub mod enrollment;
pub mod history;
pub mod logs;
pub mod sessions;
pub mod templates;
pub(crate) mod uploads;
pub mod workspace;

use crate::app::{AppState, WebState, request_guard, serve_frontend_fallback};
use crate::auth::{GrantScope, Owner};
use axum::extract::{DefaultBodyLimit, FromRequestParts, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::response::Response;
use axum::routing::MethodRouter;
use axum::{Router, middleware};

pub(crate) const BODY_LIMIT: usize = 128 * 1024;

pub(crate) fn terminal_socket(ws: WebSocketUpgrade) -> WebSocketUpgrade {
    const LIMIT: usize = 512 * 1024;
    ws.max_message_size(LIMIT).max_frame_size(LIMIT)
}

// Only these routes are mounted on the outbound tunnel. The public Gateway
// uses their templates to route requests and journal operations without URLs.
pub(crate) const TERMINAL: &str = "/api/terminal";
pub(crate) const CHAT: &str = "/api/chat";
pub(crate) const FILE_VIEW: &str = "/api/file-views/{token}";

#[derive(Clone)]
pub(crate) struct ResultCount(pub usize);

type Routes = Vec<(&'static str, MethodRouter<AppState>)>;

pub(crate) fn workspace_routes() -> impl Iterator<Item = (&'static str, MethodRouter<AppState>)> {
    [
        workspace::routes(),
        desktop::workspace_routes(),
        sessions::routes(),
        templates::routes(),
        uploads::routes(),
        chat::routes(),
        history::routes(),
        logs::routes(),
        enrollment::routes(),
    ]
    .into_iter()
    .flatten()
}

pub(crate) fn workspace_router() -> Router<AppState> {
    workspace_routes().fold(Router::new(), |router, (path, method)| router.route(path, method))
}

/// Mobile shares these web operations using the existing app credential.
/// Never fall back to a browser cookie for an invalid app token.
pub(crate) fn app_operation(parts: &Parts) -> bool {
    parts.headers.contains_key("authorization")
        && matches!(
            parts.uri.path(),
            CHAT | "/api/history/search" | "/api/history/context" | "/api/history/message"
        )
}

// Only the authenticated tunnel can insert a bound owner. A browser cannot
// supply or override it with a header, cookie or token.
impl FromRequestParts<AppState> for Owner {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        if let Some(owner) = parts.extensions.get::<Owner>() {
            return Ok(owner.clone());
        }
        if app_operation(parts) {
            return state
                .desktop
                .authorize(&parts.headers)
                .map_err(|e| e.into_response_for_mode(state.deployment.mode()));
        }
        state
            .deployment
            .owner_from_headers(&parts.headers)
            .await
            .map_err(|e| e.into_response_for_mode(state.deployment.mode()))
    }
}

impl FromRequestParts<AppState> for GrantScope {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &AppState) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<Owner>().cloned()))
    }
}

pub fn build_router(state: AppState) -> Router {
    let workspace = workspace_router()
        .merge(workspace::public_routes())
        .merge(enrollment::machine_routes())
        .with_state(state.clone());
    let routes =
        workspace.merge(crate::gateway::pairing_routes(&state)).merge(auth::account_routes(None));
    public_router(state.web, routes)
}

pub(crate) fn public_router(state: WebState, routes: Router<WebState>) -> Router {
    routes
        .fallback(serve_frontend_fallback)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(state.clone(), request_guard))
        .with_state(state)
}

//! Axum router composition assembling all Phase 5 HTTP & WebSocket routes, request-guard
//! middleware, and static SPA fallback.

pub mod auth;
pub mod chat;
pub mod desktop;
pub mod enrollment;
pub mod history;
pub mod logs;
pub(crate) mod reads;
pub mod sessions;
pub mod workspace;

use crate::app::{AppState, WebState, request_guard, serve_frontend_fallback};
use axum::extract::DefaultBodyLimit;
use axum::{middleware, Router};

pub fn build_router(state: AppState) -> Router {
    let workspace = Router::new()
        .merge(reads::router())
        .merge(workspace::router())
        .merge(enrollment::router())
        .merge(sessions::router())
        .merge(desktop::router())
        .merge(chat::router())
        .merge(history::router())
        .merge(logs::router())
        .with_state(state.clone());
    let routes = workspace
        .merge(crate::gateway::pairing_routes(&state))
        .merge(auth::account_routes(None));
    public_router(state.web, routes)
}

pub(crate) fn public_router(state: WebState, routes: Router<WebState>) -> Router {
    routes
        .fallback(serve_frontend_fallback)
        .layer(DefaultBodyLimit::max(128 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), request_guard))
        .with_state(state)
}

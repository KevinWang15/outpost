//! Axum router composition assembling all Phase 5 HTTP & WebSocket routes, request-guard
//! middleware, and static SPA fallback.

pub mod auth;
pub mod chat;
pub mod desktop;
pub mod enrollment;
pub mod history;
pub mod logs;
pub mod sessions;
pub mod workspace;

use crate::app::{request_guard, serve_frontend_fallback, AppState};
use axum::extract::DefaultBodyLimit;
use axum::{middleware, Router};

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .merge(workspace::router())
        .merge(auth::router())
        .merge(enrollment::router())
        .merge(sessions::router())
        .merge(desktop::router())
        .merge(chat::router())
        .merge(history::router())
        .merge(logs::router())
        .fallback(serve_frontend_fallback)
        .layer(DefaultBodyLimit::max(128 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), request_guard))
        .with_state(state)
}

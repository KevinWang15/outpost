//! Outpost server library (`outpost-server`).
//!
//! Multi-threaded Tokio + Axum HTTP/WebSocket server backed by `outpost.sqlite` (WAL) with full
//! Local + Hosted parity, true streaming 256 MiB session file transfers, 6-target machine asset
//! installers, and zero-copy terminal brokering.

mod account_mail;
pub mod activity_bus;
pub mod app;
pub mod auth;
pub mod chat;
pub mod db;
pub mod error;
pub mod gateway;
pub mod history;
pub mod installations;
pub mod logs;
pub mod loopback;
pub mod machine_assets;
pub mod machines;
pub mod rate_limit;
pub mod routes;
pub mod sessions;
pub mod signed;
pub mod software;
pub mod supervisor;
pub mod terminal;
pub mod transport;

use crate::app::AppState;
use axum::extract::connect_info::Connected;
use axum::serve::IncomingStream;
use axum::Router;
use std::net::SocketAddr;
use tokio::net::{TcpListener, TcpStream};

/// Build the complete HTTP + WebSocket Axum router for `state`.
pub fn build_router(state: AppState) -> Router {
    routes::build_router(state)
}

/// Wrapper around [`TcpListener`] setting `TCP_NODELAY = true` on every accepted connection.
pub struct NoDelayListener(pub TcpListener);

/// Peer address extracted by `into_make_service_with_connect_info::<PeerAddr>()` on `NoDelayListener`.
#[derive(Debug, Clone, Copy)]
pub struct PeerAddr(pub SocketAddr);

impl Connected<IncomingStream<'_, NoDelayListener>> for PeerAddr {
    fn connect_info(stream: IncomingStream<'_, NoDelayListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

impl axum::serve::Listener for NoDelayListener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    return (stream, addr);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "TCP accept error");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// Serve `router` over `listener` with `TCP_NODELAY` enabled on every accepted connection.
pub async fn serve_with_nodelay(
    listener: TcpListener,
    router: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let make_svc = router.into_make_service_with_connect_info::<PeerAddr>();
    axum::serve(NoDelayListener(listener), make_svc)
        .with_graceful_shutdown(shutdown)
        .await
}

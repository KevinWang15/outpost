//! Browser transport. A single upstream origin is pinned by the development
//! server. Workspace identity and launch validation always use that origin.
pub mod files;

use crate::{ServiceError, auth::server_origin, error::Result};
use std::sync::OnceLock;

struct Proxy {
    server: String,
    origin: String,
}
static PROXY: OnceLock<Proxy> = OnceLock::new();

pub fn configure(server: &str) -> Result<()> {
    let server = server_origin(server)?;
    let origin = web_sys::window()
        .and_then(|w| w.location().origin().ok())
        .ok_or_else(|| ServiceError::new("No preview window."))?;
    PROXY.set(Proxy { server, origin }).map_err(|_| ServiceError::new("Preview already configured."))
}

pub fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::new())
}

pub(crate) fn endpoint(origin: &str, path: &str) -> Result<String> {
    let proxy = PROXY
        .get()
        .filter(|p| p.server == origin)
        .ok_or_else(|| ServiceError::new("Use the server configured with --server in the mobile preview."))?;
    Ok(format!("{}{path}", proxy.origin))
}

pub async fn resolve_server_address(_: &reqwest::Client, address: &str) -> Result<String> {
    let origin = server_origin(address)?;
    endpoint(&origin, "")?;
    Ok(origin)
}

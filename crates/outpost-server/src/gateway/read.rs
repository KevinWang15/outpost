//! Workspace HTTP reads. Both endpoints
//! classify the exact method and path. Only a validated path and body cross the tunnel.
//! Browser credentials stay at the Gateway. Each tunnel has a fixed workspace owner.
use super::{
    policy::{Link, single},
    transport::READY,
};
use crate::{app::AppState, auth::Owner, routes::reads};
use anyhow::{Result, ensure};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use outpost_protocol::validate::is_uuid_lower;
use serde_json::Value;
use uuid::Uuid;

pub(super) const LOGIN: &str = "x-outpost-login-id";
pub(super) const ID: &str = "x-outpost-operation-id";
const MAX_RESPONSE: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct Read {
    pub route: &'static reads::Route,
    pub request: Request<Bytes>,
}

impl Read {
    pub async fn parse(req: Request) -> Result<Self, StatusCode> {
        let (parts, body) = req.into_parts();
        let route = parts
            .uri
            .path_and_query()
            .and_then(|uri| reads::lookup(uri.as_str()))
            .ok_or(StatusCode::NOT_FOUND)?;
        if parts.method != route.method {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        if parts.method == Method::POST
            && !single(&parts.headers, "content-type")
                .and_then(|v| v.split(';').next())
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
        {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let limit = if parts.method == Method::GET { 0 } else { 32 * 1024 };
        let bytes = to_bytes(body, limit).await.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        Ok(Self { route, request: Request::from_parts(parts, bytes) })
    }

    pub async fn send(self, link: &Link, login: &str, id: Uuid) -> Result<Reply> {
        let req = Request::builder()
            .uri(format!("https://workstation{}", self.request.uri().path()))
            .method(self.route.method.clone())
            .header(LOGIN, login)
            .header(ID, id.to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(self.request.into_body()))?;
        let mut sender = link.sender.clone();
        sender.ready().await?;
        let response = sender.send_request(req).await?;
        let status = response.status();
        ensure!(
            status == StatusCode::OK || status.is_client_error(),
            "unexpected workspace response"
        );
        let bytes = to_bytes(Body::new(response.into_body()), MAX_RESPONSE).await?;
        let value: Value = serde_json::from_slice(&bytes)?;
        let results = match self.route.items {
            Some(pointer) if status.is_success() => {
                let items = value.pointer(pointer).and_then(Value::as_array);
                Some(items.ok_or_else(|| anyhow::anyhow!("invalid result list"))?.len())
            }
            _ => {
                ensure!(value.is_object(), "invalid response");
                None
            }
        };
        // Construct a fresh response. In particular no cookies, redirects or
        // HTML from a workstation may be served under the shared public origin.
        Ok(Reply { status, bytes, results })
    }
}

pub(super) struct Reply {
    pub status: StatusCode,
    pub bytes: Bytes,
    pub results: Option<usize>,
}

pub(super) fn workstation(
    state: &AppState,
    owner: Owner,
    terminal: Option<crate::terminal::PairingActive>,
) -> Router {
    let reads = reads::paired(state, owner.clone()).route_layer(middleware::from_fn(validate));
    match terminal {
        Some(current) => reads.merge(super::terminal::workstation(state, owner, current)).route(
            READY,
            get(|| async { (StatusCode::NO_CONTENT, [(super::terminal::CAPABILITY, "1")]) }),
        ),
        None => reads.route(READY, get(|| async { StatusCode::NO_CONTENT })),
    }
}

async fn validate(req: Request, next: Next) -> Response {
    if ![LOGIN, ID].iter().all(|name| single(req.headers(), name).is_some_and(is_uuid_lower)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match Read::parse(req).await {
        Ok(read) => next.run(read.request.map(Body::from)).await,
        Err(status) => status.into_response(),
    }
}

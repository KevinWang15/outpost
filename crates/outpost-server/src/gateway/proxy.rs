//! HTTP and WebSocket admission for the selected workspace. The tunnel has
//! exactly one destination, the in-process workspace router on the paired server.
use super::{
    Rejection, Service,
    audit::Event,
    policy::{Link, REVISION_HEADER, SERVER_HEADER, VERSION_HEADER, single},
    transport::READY,
};
use crate::{
    app::AppState,
    auth::{DESKTOP_OWNER_PREFIX, Owner},
    routes::desktop::AppSession,
    routes::{BODY_LIMIT, FILE_VIEW, ResultCount, workspace_router},
};
use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, MatchedPath, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{StreamExt, stream};
use hyper::body::Body as _;
use outpost_protocol::validate::is_uuid_lower;
use std::{future::Future, io, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const RESULTS: &str = "x-outpost-results";
const LOGIN: &str = "x-outpost-login-id";
const APP_ORIGIN: &str = "x-outpost-app-origin";
const APP_ACCOUNT: &str = "x-outpost-app-account";

pub(super) fn workstation(
    state: &AppState,
    user: &str,
    server: &str,
    current: impl Fn() -> bool + Send + Sync + Clone + 'static,
) -> Router {
    let user = user.to_owned();
    let server = server.to_owned();
    workspace_router()
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .route_layer(middleware::from_fn(move |mut req: Request, next: Next| {
            let user_id = user.clone();
            let server = server.clone();
            let valid = current();
            async move {
                if !valid {
                    return StatusCode::FORBIDDEN.into_response();
                }
                let Some(login) = single(req.headers(), LOGIN) else {
                    return StatusCode::FORBIDDEN.into_response();
                };
                let app = login.strip_prefix(DESKTOP_OWNER_PREFIX);
                if !is_uuid_lower(app.unwrap_or(login)) {
                    return StatusCode::FORBIDDEN.into_response();
                }
                let owner = Owner::gateway(user_id, &server, login);
                if req.uri().path().starts_with("/api/desktop/") {
                    let (Some(_), Some(origin), Some(account)) = (
                        app,
                        single(req.headers(), APP_ORIGIN),
                        single(req.headers(), APP_ACCOUNT),
                    ) else {
                        return StatusCode::FORBIDDEN.into_response();
                    };
                    let session = AppSession {
                        owner: owner.clone(),
                        server: origin.to_owned(),
                        account_id: account.to_owned(),
                        login_id: login.to_owned(),
                    };
                    req.extensions_mut().insert(session);
                }
                req.extensions_mut().insert(owner);
                let mut response = next.run(req).await;
                if let Some(ResultCount(n)) = response.extensions_mut().remove() {
                    response.headers_mut().insert(RESULTS, n.into());
                }
                response
            }
        }))
        .route(READY, get(|| async { StatusCode::NO_CONTENT }))
        .with_state(state.clone())
}

pub(super) struct Access {
    pub link: Arc<Link>,
    pub event: Event,
    uri: String,
}

fn length(headers: &HeaderMap) -> usize {
    single(headers, "content-length")
        .and_then(|v| v.parse().ok())
        .filter(|&n| n <= i64::MAX as usize)
        .unwrap_or_default()
}

impl Service {
    // Fetch can set headers. WebSocket, EventSource, iframe and download links
    // carry the same non-secret selection as a final query parameter instead.
    pub(super) fn access(
        &self,
        owner: Owner,
        headers: &HeaderMap,
        uri: &Uri,
        operation: String,
    ) -> Result<Access, Rejection> {
        let mut path = uri.path_and_query().expect("workspace path").as_str();
        let (server, version, revision) = if headers.contains_key(SERVER_HEADER) {
            (
                single(headers, SERVER_HEADER),
                single(headers, VERSION_HEADER),
                single(headers, REVISION_HEADER),
            )
        } else {
            let suffix =
                uri.query().and_then(|q| q.rsplit('&').next()).ok_or_else(super::unbound)?;
            let selection = suffix.strip_prefix("_outpost=").ok_or_else(super::unbound)?;
            path = &path[..path.len() - suffix.len() - 1];
            let mut parts = selection.splitn(3, '.');
            let id = parts.next();
            let revision = parts.next();
            (id, parts.next(), revision)
        };
        let (id, revision, link) = self.admit(&owner, server, version, revision)?;
        if self.audit.failed.is_cancelled() || self.shutdown.is_cancelled() {
            return Err(super::unavailable());
        }
        let event = Event::request(owner, id, revision, operation, length(headers));
        Ok(Access { link, event, uri: format!("https://workstation{path}") })
    }

    pub(super) async fn expired(&self, access: &Access) -> Rejection {
        loop {
            if let Err(reason) = self.check_access(Some(&access.link), &access.event.owner) {
                return reason;
            }
            tokio::select! {
                _ = self.audit.failed.cancelled() => (),
                _ = access.link.closed.cancelled() => (),
                _ = self.shutdown.cancelled() => (),
                _ = tokio::time::sleep(Duration::from_secs(2)) => (),
            }
        }
    }
}

impl Access {
    pub fn request(&self, method: Method) -> axum::http::request::Builder {
        Request::builder().uri(&self.uri).method(method).header(LOGIN, &self.event.owner.login_id)
    }
}

pub(super) async fn forward(
    State(s): State<Arc<Service>>,
    owner: Owner,
    path: MatchedPath,
    req: Request,
) -> Result<Response, Rejection> {
    if !matches!(
        *req.method(),
        Method::GET | Method::POST | Method::PUT | Method::DELETE | Method::PATCH | Method::HEAD
    ) {
        return Err(super::reject(StatusCode::METHOD_NOT_ALLOWED, "Unsupported server request method."));
    }
    let template = path.as_str();
    let operation = format!("{} {template}", req.method());
    let mut access = s.access(owner, req.headers(), req.uri(), operation)?;
    let permit = s.request_permit(&access.event.owner)?;
    s.barrier(Some(&access.link), &access.event).await?;

    // Build a new request instead of forwarding browser credentials, proxy
    // headers, hop-by-hop options or a user-supplied authority.
    let mut request = access.request(req.method().clone());
    if template.starts_with("/api/desktop/") {
        request = request
            .header(
                APP_ORIGIN,
                s.web.deployment.origin_for_request(req.headers()),
            )
            .header(APP_ACCOUNT, &access.event.owner.user_id);
    }
    for key in [
        "content-type",
        "content-length",
        "x-file-name",
        "range",
        "if-range",
    ] {
        if let Some(value) = req.headers().get(key) {
            request = request.header(key, value);
        }
    }
    if template.starts_with("/api/chat/")
        && let Some(auth) =
            single(req.headers(), "authorization").filter(|s| s.starts_with("Bearer "))
    {
        request = request.header(header::AUTHORIZATION, auth);
    }
    let mut sender = access.link.sender.clone();
    let send = async {
        // Hyper pumps request bodies independently. Cancel that pump as soon
        // as this future is dropped, including an early error response.
        let cancelled = CancellationToken::new();
        let _guard = cancelled.clone().drop_guard();
        let request = request.body(guarded(req.into_body(), cancelled.cancelled_owned()))?;
        sender.ready().await?;
        Ok::<_, anyhow::Error>(sender.send_request(request).await?)
    };
    // Do not put a wall-clock limit on a streaming upload or download.
    let result = tokio::select! {
        biased;
        error = s.expired(&access) => return Err(error),
        result = send => result,
    };
    let response = match result {
        Ok(reply) => {
            access.event.results = single(reply.headers(), RESULTS)
                .and_then(|s| s.parse::<u32>().ok())
                .map(|n| n as usize);
            response_for_browser(template, reply)
        }
        Err(_) => bad_gateway(),
    };
    access.event.bytes = length(response.headers());
    access.event.status = Some(response.status().as_u16());
    s.barrier(Some(&access.link), &access.event).await?;

    // Keep the permit and revocation checks until the last byte. A cancelled
    // transfer must fail instead of returning a clean EOF.
    Ok(response.map(|body| {
        guarded(body, async move {
            let _permit = permit;
            let _ = s.expired(&access).await;
        })
    }))
}

fn guarded(body: Body, expired: impl Future<Output = ()> + Send + 'static) -> Body {
    if body.is_end_stream() {
        return body;
    }
    let stream = (body.into_data_stream(), Box::pin(expired));
    Body::from_stream(stream::try_unfold(stream, |(mut body, mut expired)| async move {
        tokio::select! {
            biased;
            _ = &mut expired => Err(io::Error::other("Remote access ended")),
            item = body.next() => Ok(item.transpose().map_err(io::Error::other)?.map(|chunk| (chunk, (body, expired)))),
        }
    }))
}

fn bad_gateway() -> Response {
    super::reject(StatusCode::BAD_GATEWAY, "The selected server could not complete this request.")
        .into_response()
}

// The paired server supplies data under a shared origin. It cannot set cookies,
// redirect the browser or choose the security policy of a document.
fn response_for_browser(template: &str, reply: hyper::Response<hyper::body::Incoming>) -> Response {
    let (parts, body) = reply.into_parts();
    let h = &parts.headers;
    if parts.status.is_server_error() || parts.status.is_redirection() {
        return bad_gateway();
    }
    let mut result = Response::builder().status(parts.status);
    let mime = single(h, "content-type").unwrap_or_default().split(';').next().unwrap_or("").trim();
    let attachment = single(h, "content-disposition").filter(|v| v.starts_with("attachment;"));
    let content_type = if let Some(disposition) = attachment {
        result = result.header(header::CONTENT_DISPOSITION, disposition);
        "application/octet-stream"
    } else if template == FILE_VIEW && matches!(mime, "text/html" | "application/pdf") {
        let policy = if mime == "text/html" {
            format!("sandbox {}; frame-ancestors 'self'", crate::signed::PAGE_SANDBOX)
        } else {
            "frame-ancestors 'self'".to_owned()
        };
        result = result
            .header(header::CONTENT_SECURITY_POLICY, policy)
            .header("x-frame-options", "SAMEORIGIN")
            .header("cross-origin-resource-policy", "same-origin");
        if mime == "text/html" { "text/html; charset=utf-8" } else { "application/pdf" }
    } else {
        match mime {
            "application/json" => "application/json",
            "application/x-ndjson" | "text/event-stream" => {
                result = result.header("x-accel-buffering", "no");
                mime
            }
            _ => "text/plain; charset=utf-8",
        }
    };
    for key in [
        header::CONTENT_LENGTH,
        header::ACCEPT_RANGES,
        header::CONTENT_RANGE,
        header::ETAG,
    ] {
        if let Some(value) = h.get(&key) {
            result = result.header(key, value);
        }
    }
    result
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::new(body))
        .expect("validated response headers")
}

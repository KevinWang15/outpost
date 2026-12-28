//! Requests to an Outpost server, marked as Outpost's own, with the app login's
//! bearer token for authenticated Desktop API calls. They never follow
//! redirects or keep cookies, and give up after 30 seconds unless they allow longer.
use super::{auth, types::SessionRef};
use crate::{ServiceError, error::Result};
use futures_util::StreamExt;
use reqwest::{Method, StatusCode};
#[cfg(not(target_family = "wasm"))]
use crate::auth::server_origin;
use serde_json::{Value, json};
use std::{fmt::Write, time::Duration};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(not(target_family = "wasm"))]
const SERVER_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// The most a response may hold.
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

/// Reasons an error gives that the app acts on (`errorCodes` in shared/errors.ts).
const ERROR_CODES: &[&str] = &["directory-missing", "email-not-verified"];
/// Session form fields an error can name (`errorFields`).
const ERROR_FIELDS: &[&str] = &[
    "name",
    "tool",
    "rootDir",
    "conversation",
    "branch",
    "instructions",
    "model",
    "contextWindow",
    "reasoningEffort",
    "mode",
    "mcpServers",
    "args",
    "env",
    "proxy",
    "provider",
];

/// HTTPS and WSS share one provider even when the app enables several.
#[cfg(not(target_family = "wasm"))]
pub fn install_tls() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The client every request uses: no redirects, no cookies and no proxy, as the
/// terminal connections.
#[cfg(not(target_family = "wasm"))]
pub fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|error| ServiceError::new(error.to_string()))
}

pub fn authorization_call(state: &str, verifier: &str, account_id: Option<&str>) -> Call {
    let mut body = json!({ "state": state, "challenge": auth::challenge(verifier) });
    if let Some(id) = account_id {
        body["accountId"] = json!(id);
    }
    Call::post("/authorizations").json(body)
}

pub fn approval_url(origin: &str, answer: Option<Value>) -> Result<String> {
    let request = answer
        .as_ref()
        .and_then(|answer| answer["requestId"].as_str())
        .filter(|id| auth::valid_proof(id))
        .ok_or_else(|| ServiceError::new("Invalid server authorization response."))?;
    Ok(format!("{origin}/desktop/authorize?request={request}"))
}

/// A short-lived authorization code is exchanged for an app-specific login.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credential {
    pub token: String,
    pub expires_at: i64,
    pub account: auth::Account,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<crate::workspace::Directory>,
}

impl Credential {
    pub fn valid_at(&self, now_ms: i64) -> bool {
        auth::valid_app_token(&self.token)
            && auth::valid_login(&self.account, self.expires_at)
            && self.gateway.as_ref().is_none_or(|g| g.valid())
            && self.expires_at > now_ms
    }
}

#[cfg(target_family = "wasm")]
pub use crate::browser::{client, resolve_server_address};
#[cfg(target_family = "wasm")]
pub(crate) use crate::browser::endpoint;

#[cfg(not(target_family = "wasm"))]
pub(crate) fn endpoint(origin: &str, path: &str) -> Result<String> {
    Ok(format!("{origin}{path}"))
}

pub async fn exchange(
    client: &reqwest::Client,
    origin: &str,
    code: &str,
    verifier: &str,
    now_ms: i64,
) -> Result<Credential> {
    let call = Call::post("/token").json(json!({ "code": code, "verifier": verifier }));
    send(client, origin, None, &call)
        .await?
        .and_then(|answer| serde_json::from_value::<Credential>(answer).ok())
        .filter(|c| c.valid_at(now_ms))
        .ok_or_else(|| ServiceError::new("Invalid app login response."))
}

pub fn launch_call(session: &SessionRef) -> Call {
    Call::post(format!(
        "/targets/{}/sessions/{}/connect",
        encode(&session.target_id),
        encode(&session.session_id)
    ))
}

/// Resolve a typed server address before asking for trust or starting sign-in.
#[cfg(not(target_family = "wasm"))]
pub async fn resolve_server_address(client: &reqwest::Client, address: &str) -> Result<String> {
    let address = address.trim();
    if address.is_empty() || address.starts_with('/') || address.contains("://") {
        return server_origin(address);
    }
    if let Ok(origin) = server_origin(address) {
        return Ok(origin);
    }

    let https = server_origin(&format!("https://{address}"))?;
    let Ok(http) = server_origin(&format!("http://{address}")) else {
        return Ok(https);
    };
    // Only loopback addresses can use HTTP. A response over TLS keeps HTTPS,
    // even if the server reports an application error or a redirect.
    for origin in [https, http] {
        if client.head(format!("{origin}/health")).timeout(SERVER_PROBE_TIMEOUT).send().await.is_ok() {
            return Ok(origin);
        }
    }
    Err(ServiceError::new("Could not connect to this server over HTTPS or HTTP. Check its address."))
}

/// Discover Outpost in local mode without sending credentials or starting sign-in.
#[cfg(not(target_family = "wasm"))]
pub async fn local_server_running(client: &reqwest::Client, origin: &str) -> bool {
    let call = Call {
        method: Method::GET,
        path: "/api/auth/session".into(),
        body: None,
        timeout: SERVER_PROBE_TIMEOUT,
    };
    matches!(send(client, origin, None, &call).await, Ok(Some(session))
        if session["mode"] == "local" && session.get("user").is_some_and(Value::is_null))
}

/// One request: its method, path, JSON body and time limit.
#[derive(Clone, Debug)]
pub struct Call {
    method: Method,
    path: String,
    body: Option<Value>,
    timeout: Duration,
}

#[derive(Clone, Copy)]
pub enum HistoryRead {
    Search,
    Context,
    Message,
}

impl Call {
    pub fn history(read: HistoryRead, body: Value) -> Self {
        let path = match read {
            HistoryRead::Search => "/api/history/search",
            HistoryRead::Context => "/api/history/context",
            HistoryRead::Message => "/api/history/message",
        };
        Self {
            method: Method::POST,
            path: path.to_owned(),
            body: Some(body),
            timeout: Duration::from_secs(60),
        }
    }

    #[cfg(target_family = "wasm")]
    pub fn get_path(&self) -> Option<&str> {
        (self.method == Method::GET).then_some(&self.path)
    }

    pub fn new(method: Method, path: impl Into<String>) -> Self {
        Self { method, path: format!("/api/desktop{}", path.into()), body: None, timeout: DEFAULT_TIMEOUT }
    }
    pub fn get(path: impl Into<String>) -> Self {
        Self::new(Method::GET, path)
    }
    pub fn post(path: impl Into<String>) -> Self {
        Self::new(Method::POST, path)
    }
    pub fn json(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// What a cancelled request fails with; whoever cancelled it does not report it.
pub fn aborted() -> ServiceError {
    ServiceError::new("This operation was aborted.")
}

/// Send `call` to the server at `origin`. A 204 answers None. A server's refusal
/// fails with its status and the message, field and code its body gives
/// (`ServerApiError`); a server that cannot be reached fails without a status.
pub async fn send(
    client: &reqwest::Client,
    origin: &str,
    token: Option<&str>,
    call: &Call,
) -> Result<Option<Value>> {
    send_with(
        client,
        origin,
        token.map(bearer).transpose()?.unwrap_or_default(),
        call,
    )
    .await
}

pub(crate) fn bearer(token: &str) -> Result<reqwest::header::HeaderMap> {
    use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
    let mut headers = HeaderMap::new();
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| ServiceError::new("Invalid app token."))?;
    value.set_sensitive(true);
    headers.insert(AUTHORIZATION, value);
    Ok(headers)
}

pub(crate) async fn send_with(
    client: &reqwest::Client,
    origin: &str,
    headers: reqwest::header::HeaderMap,
    call: &Call,
) -> Result<Option<Value>> {
    let exchange = async {
        let mut request = client
            .request(call.method.clone(), endpoint(origin, &call.path)?)
            .header("x-outpost-request", "1")
            .headers(headers);
        if let Some(body) = &call.body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(unreachable)?;
        let status = response.status();
        if status == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        if status.is_redirection() {
            return Err(ServiceError::new("The server redirected the request. Check its address."));
        }
        if status == StatusCode::RESET_CONTENT {
            return Err(ServiceError::new("The server returned an empty response."));
        }
        let mut body = Vec::new();
        let mut stream = Box::pin(response.bytes_stream());
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(unreachable)?;
            if body.len() + chunk.len() > RESPONSE_LIMIT {
                return Err(ServiceError::new("The server response is too large."));
            }
            body.extend_from_slice(&chunk);
        }
        let data: Value = serde_json::from_slice(&body).map_err(|_| {
            ServiceError::new(
                "This server did not return a valid Outpost response. Check its address and version.",
            )
            .with_status(status.as_u16())
        })?;
        if !status.is_success() {
            return Err(refusal(status.as_u16(), &data));
        }
        Ok(Some(data))
    };
    // Fetch futures hold JS objects. The web client polls them only on the browser thread.
    #[cfg(target_family = "wasm")]
    let exchange = send_wrapper::SendWrapper::new(exchange);
    crate::runtime::timeout(call.timeout, exchange)
        .await
        .unwrap_or_else(|_| Err(ServiceError::new("The server did not respond in time.")))
}

/// A server's error response (`{message, field?, code?}`) as an error with its status.
fn refusal(status: u16, data: &Value) -> ServiceError {
    let message = match data["message"].as_str() {
        Some(message) => message.chars().take(1024).collect(),
        None => format!("Server returned {status}."),
    };
    let mut error = ServiceError::new(message).with_status(status);
    if let Some(field) = data["field"].as_str().filter(|field| ERROR_FIELDS.contains(field)) {
        error = error.with_field(field);
    }
    if let Some(code) = data["code"].as_str().filter(|code| ERROR_CODES.contains(code)) {
        error = error.with_code(code);
    }
    error
}

#[cfg(target_family = "wasm")]
fn unreachable(_: reqwest::Error) -> ServiceError {
    ServiceError::new("Could not contact the preview server.")
}

#[cfg(not(target_family = "wasm"))]
fn unreachable(error: reqwest::Error) -> ServiceError {
    ServiceError::new(if error.is_connect() {
        "Could not connect to this server."
    } else {
        "Could not contact this server."
    })
}

/// Revoke an app login on its server, in the background: signing out never waits
/// for the network, and a failure changes nothing here.
#[cfg(not(target_family = "wasm"))]
pub fn revoke(client: &reqwest::Client, origin: &str, token: &str) {
    let (client, origin, token) = (client.clone(), origin.to_owned(), token.to_owned());
    tokio::spawn(async move {
        let _ = send(&client, &origin, Some(&token), &Call::post("/logout")).await;
    });
}

/// A path or query component, encoded as `encodeURIComponent` does.
pub fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn server_addresses_keep_explicit_schemes_and_default_to_https_for_remote_hosts() {
        let client = client().unwrap();
        for (address, origin) in [
            ("outpost.example:8443", "https://outpost.example:8443"),
            ("https://localhost:8443", "https://localhost:8443"),
            ("http://127.0.0.1:6620", "http://127.0.0.1:6620"),
            ("http://[::1]:6620", "http://[::1]:6620"),
        ] {
            assert_eq!(resolve_server_address(&client, address).await.unwrap(), origin);
        }
        for address in
            ["http://outpost.example", "ftp://localhost", "//localhost", "localhost/path", "user@localhost"]
        {
            assert!(resolve_server_address(&client, address).await.is_err(), "{address}");
        }
    }

    #[test]
    fn refusals_keep_the_details_clients_know() {
        let error = refusal(
            400,
            &json!({"message":"Choose a directory.","field":"rootDir","code":"directory-missing"}),
        );
        assert_eq!(
            error,
            ServiceError::new("Choose a directory.")
                .with_status(400)
                .with_field("rootDir")
                .with_code("directory-missing")
        );
        let unknown = refusal(409, &json!({"message":"x","field":"secret","code":"other"}));
        assert_eq!((unknown.field, unknown.code), (None, None));
        assert_eq!(refusal(502, &json!({"error":"x"})).message, "Server returned 502.");
        assert_eq!(refusal(500, &json!({"message":"m".repeat(2000)})).message.len(), 1024);
    }

    #[test]
    fn components_are_encoded_as_javascript_does() {
        assert_eq!(encode("~/work/my dir"), "~%2Fwork%2Fmy%20dir");
        assert_eq!(encode("a-b_c.d!e*'()"), "a-b_c.d!e*'()");
        assert_eq!(encode("界"), "%E7%95%8C");
    }
}

//! Requests to an Outpost server's Desktop API: under `/api/desktop`,
//! marked as Outpost's own, with the app login's bearer token. They never follow
//! redirects or keep cookies, and give up after 30 seconds unless they allow longer.
use crate::service::{ServiceError, error::Result};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use std::{fmt::Write, time::Duration};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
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
    "mode",
    "mcpServers",
    "args",
    "env",
    "proxy",
];

/// The client every request uses: no redirects, no cookies and no proxy, as the
/// terminal connections.
pub fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|error| ServiceError::new(error.to_string()))
}

/// One request: its method, path under `/api/desktop`, JSON body and time limit.
#[derive(Clone, Debug)]
pub struct Call {
    method: Method,
    path: String,
    body: Option<Value>,
    timeout: Duration,
}

impl Call {
    pub fn new(method: Method, path: impl Into<String>) -> Self {
        Self { method, path: path.into(), body: None, timeout: DEFAULT_TIMEOUT }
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
pub async fn send(client: &reqwest::Client, origin: &str, token: Option<&str>, call: &Call) -> Result<Option<Value>> {
    let exchange = async {
        let mut request = client
            .request(call.method.clone(), format!("{origin}/api/desktop{}", call.path))
            .header("x-outpost-request", "1");
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some(body) = &call.body {
            request = request.json(body);
        }
        let mut response = request.send().await.map_err(unreachable)?;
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
        while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
            if body.len() + chunk.len() > RESPONSE_LIMIT {
                return Err(ServiceError::new("The server response is too large."));
            }
            body.extend_from_slice(&chunk);
        }
        let data: Value = serde_json::from_slice(&body).map_err(|_| {
            ServiceError::new("This server did not return a valid Outpost response. Check its address and version.")
                .with_status(status.as_u16())
        })?;
        if !status.is_success() {
            return Err(refusal(status.as_u16(), &data));
        }
        Ok(Some(data))
    };
    tokio::time::timeout(call.timeout, exchange)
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

fn unreachable(error: reqwest::Error) -> ServiceError {
    ServiceError::new(if error.is_connect() {
        "Could not connect to this server."
    } else {
        "Could not contact this server."
    })
}

/// Revoke an app login on its server, in the background: signing out never waits
/// for the network, and a failure changes nothing here.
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

    #[test]
    fn refusals_keep_the_details_clients_know() {
        let error =
            refusal(400, &json!({"message":"Choose a directory.","field":"rootDir","code":"directory-missing"}));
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

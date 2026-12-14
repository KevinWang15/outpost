//! Validate server addresses, app links, logins, session lists and terminal
//! launch grants before a native client uses them.
use crate::{
    ServiceError,
    error::Result,
    panes::valid_terminal_token,
    types::{DesktopLaunch, SessionRef, is_harness_id},
};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::time::Duration;

/// How long a browser sign-in waits for approval (`desktopAuthorizationLifetime`).
pub const AUTHORIZATION_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// The largest integer JavaScript represents exactly (`Number.MAX_SAFE_INTEGER`).
pub const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// A string's length as JavaScript counts it, the unit Outpost's limits use.
pub fn js_length(value: &str) -> usize {
    value.encode_utf16().count()
}

/// Present, and at most `limit` long.
pub fn text(value: &str, limit: usize) -> bool {
    !value.is_empty() && js_length(value) <= limit
}

fn id_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// An account, machine or session id.
pub fn valid_id(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value.bytes().all(id_byte)
}

/// A sign-in state, code or request id: 32 random bytes in base64url (`validDesktopProof`).
pub fn valid_proof(value: &str) -> bool {
    value.len() == 43 && value.bytes().all(id_byte)
}

/// A session id as the CLI names one: a UUID, in either case.
pub fn valid_uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// An optional field that, when present, holds a value: `null` is refused.
pub fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// A JSON object read into `T`, or the error `invalid`.
pub fn parse<T: DeserializeOwned>(value: Option<Value>, invalid: &str) -> Result<T> {
    value
        .filter(Value::is_object)
        .and_then(|value| T::deserialize(value).ok())
        .ok_or_else(|| ServiceError::new(invalid))
}

/// A server address as Outpost keeps it, its origin (`serverOrigin`). Public servers
/// use HTTPS; one on this computer can use HTTP.
pub fn server_origin(value: &str) -> Result<String> {
    if value.len() > 2048 || value.chars().any(|c| c.is_whitespace() || c == '\u{feff}' || c == '\\') {
        return Err(ServiceError::new("Enter an Outpost server URL."));
    }
    let url = url::Url::parse(value).map_err(|_| ServiceError::new("Invalid URL"))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let filled = |part: Option<&str>| part.is_some_and(|part| !part.is_empty());
    if !(url.scheme() == "https" || url.scheme() == "http" && local)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || filled(url.query())
        || filled(url.fragment())
    {
        return Err(ServiceError::new(
            "Use an HTTPS server address, or HTTP on localhost, without a path or credentials.",
        ));
    }
    Ok(url.origin().ascii_serialization())
}

/// Where an `outpost://server` link leads (`DesktopEntry`): a server, the account
/// that opened it, and the session to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub server: String,
    pub account_id: Option<String>,
    pub session: Option<SessionRef>,
}

impl Entry {
    pub fn server(server: String) -> Self {
        Self { server, account_id: None, session: None }
    }
}

/// An app link from a website (`desktopEntryUrl` writes them). A session link names
/// its account; a download link only its server.
pub fn parse_entry(value: &str) -> Result<Entry> {
    let invalid = || ServiceError::new("Invalid Outpost app link.");
    if value.len() > 4096 {
        return Err(invalid());
    }
    let url = url::Url::parse(value).map_err(|_| ServiceError::new("Invalid URL"))?;
    let pairs: Vec<(String, String)> =
        url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let (account_id, target_id, session_id) = (get("account"), get("target"), get("session"));
    let paired = get("server");
    let valid = |id: &Option<String>| id.as_deref().is_some_and(valid_id);
    if url.scheme() != "outpost"
        || url.host_str() != Some("server")
        // Windows shell handoffs canonicalize the link to outpost://server/?…
        || !matches!(url.path(), "" | "/")
        || url.fragment().is_some_and(|f| !f.is_empty())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || pairs.iter().any(|(key, _)| {
            !["origin", "account", "target", "session", "server"].contains(&key.as_str())
                || pairs.iter().filter(|(other, _)| other == key).count() != 1
        })
        || paired.as_ref().is_some_and(|id| !valid_uuid(id) || session_id.is_none())
        || account_id.is_some() && !valid(&account_id)
        || (target_id.is_some() || session_id.is_some())
            && (account_id.is_none() || !valid(&target_id) || !valid(&session_id))
    {
        return Err(invalid());
    }
    let server = server_origin(&get("origin").unwrap_or_default())?;
    let Some(account_id) = account_id else {
        return Ok(Entry::server(server));
    };
    let session = target_id
        .zip(session_id)
        .map(|(target_id, session_id)| SessionRef {
            server: paired.map_or_else(|| server.clone(), |id| crate::workspace::key(&server, &id)),
            account_id: account_id.clone(),
            target_id,
            session_id,
        });
    Ok(Entry {
        server,
        account_id: Some(account_id),
        session,
    })
}

/// The `outpost://login/<state>/<code>` link a browser approval opens
/// (`desktopLoginCallback`). The code is `denied` when the person refused.
pub fn parse_login_callback(value: &str) -> Result<(String, String)> {
    let invalid = || ServiceError::new("Invalid Outpost sign-in callback.");
    let rest = value.strip_prefix("outpost://login/").ok_or_else(invalid)?;
    let (state, code) = rest.split_once('/').ok_or_else(invalid)?;
    if !valid_proof(state) || !(valid_proof(code) || code == "denied") {
        return Err(invalid());
    }
    Ok((state.to_owned(), code.to_owned()))
}

/// The person a login belongs to (`DesktopAccount`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
    /// Always present: an address, or null.
    #[serde(deserialize_with = "Option::deserialize")]
    pub email: Option<String>,
}

/// A login as the server describes it (`DesktopLogin`).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Login {
    pub account: Account,
    pub expires_at: i64,
    pub gateway: Option<crate::workspace::Directory>,
}

impl Login {
    pub fn valid(&self) -> bool {
        valid_login(&self.account, self.expires_at) && self.gateway.as_ref().is_none_or(|g| g.valid())
    }
}

/// A well-formed account and an expiry time.
pub fn valid_login(account: &Account, expires_at: i64) -> bool {
    valid_id(&account.id)
        && text(&account.name, 512)
        && account.email.as_deref().is_none_or(|email| text(email, 254))
        && (1..=MAX_SAFE_INTEGER).contains(&expires_at)
}

/// An app token: `op_app_` and 43 base64url characters.
pub fn valid_app_token(token: &str) -> bool {
    token.strip_prefix("op_app_").is_some_and(valid_proof)
}

/// A server's session list entry or created session (`DesktopSession`).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedSession {
    pub session_id: String,
    pub target_id: String,
    pub title: String,
    pub detail: String,
    pub tool: String,
    pub activity: Option<outpost_protocol::activity::SessionActivity>,
    #[serde(default, deserialize_with = "present")]
    pub last_used_at: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    pub last_activity_at: Option<f64>,
    #[serde(default)]
    pub pending_prompts: u32,
}

impl ListedSession {
    /// Display metadata for a session on `target_id`.
    pub fn valid(&self, target_id: &str) -> bool {
        valid_id(&self.session_id)
            && self.target_id == target_id
            && text(&self.title, 512)
            && js_length(&self.detail) <= 4096
            && is_harness_id(&self.tool)
            && self.activity.as_ref().is_none_or(|a| a.clone().validated().is_ok())
            && self.last_used_at.is_none_or(|at| at.is_finite() && at >= 0.)
            && self.last_activity_at.is_none_or(|at| at.is_finite() && at >= 0.)
    }

    /// The session as the catalogue lists it, on the account that asked.
    pub fn choice(self, server: &str, account_id: &str, machine: &str) -> SessionChoice {
        let session = SessionRef {
            server: server.to_owned(),
            account_id: account_id.to_owned(),
            target_id: self.target_id,
            session_id: self.session_id,
        };
        SessionChoice {
            id: session.key(),
            session,
            title: self.title,
            machine: (!machine.is_empty()).then(|| machine.to_owned()),
            detail: self.detail,
            tool: self.tool,
            last_used_at: self.last_used_at,
            last_activity_at: self.last_activity_at,
            pending_prompts: self.pending_prompts,
        }
    }
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// A session a person can open, keyed by `SessionRef::key`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionChoice {
    #[serde(flatten)]
    pub session: SessionRef,
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub detail: String,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<f64>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub pending_prompts: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchResponse {
    server: String,
    account_id: String,
    target_id: String,
    session_id: String,
    login_id: String,
    token: String,
    title: String,
    #[serde(default)]
    pending_prompts: u32,
}

/// A server's grant to attach a session's terminal, checked before the terminal gets
/// its scoped credential (`parseDesktopLaunch`).
pub fn parse_launch(value: Option<Value>) -> Result<DesktopLaunch> {
    const OUTDATED: &str = "Update the Outpost app and server to the same version, then reconnect.";
    let data: LaunchResponse = parse(value, OUTDATED)?;
    let login = data.login_id.strip_prefix("desktop:");
    if !(login.is_some_and(|id| id.len() == 36 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        && valid_id(&data.account_id)
        && valid_id(&data.target_id)
        && valid_id(&data.session_id)
        && valid_terminal_token(&data.token)
        && js_length(&data.title) <= 512)
    {
        return Err(ServiceError::new(OUTDATED));
    }
    Ok(DesktopLaunch {
        session: SessionRef {
            server: server_origin(&data.server)?,
            account_id: data.account_id,
            target_id: data.target_id,
            session_id: data.session_id,
        },
        gateway: None,
        login_id: data.login_id,
        token: data.token,
        title: data.title,
        pending_prompts: data.pending_prompts,
    })
}

/// The session a saved tab's pane showed, from its `SessionRef::key`, if it is one.
pub fn saved_session(key: &str) -> Option<SessionRef> {
    let [server, account_id, target_id, session_id]: [String; 4] = serde_json::from_str(key).ok()?;
    if ![&account_id, &target_id, &session_id].iter().all(|id| valid_id(id)) {
        return None;
    }
    if crate::workspace::address(&server).ok()? != server {
        return None;
    }
    Some(SessionRef { server, account_id, target_id, session_id })
}

/// 32 random bytes in base64url: a sign-in state or PKCE verifier.
pub fn random_proof() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the system has randomness");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The PKCE challenge for a verifier: its SHA-256 in base64url.
pub fn challenge(verifier: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()))
}

/// A random (version 4) UUID, such as a creation's request id.
pub fn random_uuid() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system has randomness");
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn server_addresses_are_https_or_local_http_origins() {
        assert_eq!(server_origin("https://Outpost.Example.com").unwrap(), "https://outpost.example.com");
        assert_eq!(server_origin("https://outpost.example.com/").unwrap(), "https://outpost.example.com");
        assert_eq!(server_origin("https://a.example:8443/?#").unwrap(), "https://a.example:8443");
        assert_eq!(server_origin("http://127.0.0.1:3000").unwrap(), "http://127.0.0.1:3000");
        assert_eq!(server_origin("http://localhost").unwrap(), "http://localhost");
        assert_eq!(server_origin("http://[::1]:8080").unwrap(), "http://[::1]:8080");
        let refused = "Use an HTTPS server address, or HTTP on localhost, without a path or credentials.";
        for value in [
            "http://outpost.example.com",
            "https://outpost.example.com/path",
            "https://user@outpost.example.com",
            "https://u:p@outpost.example.com",
            "https://outpost.example.com/?q=1",
            "https://outpost.example.com/#top",
            "ftp://outpost.example.com",
        ] {
            assert_eq!(server_origin(value).unwrap_err().message, refused, "{value}");
        }
        assert_eq!(server_origin("https://a b").unwrap_err().message, "Enter an Outpost server URL.");
        assert_eq!(server_origin("https://a\\b").unwrap_err().message, "Enter an Outpost server URL.");
        assert_eq!(server_origin("not a url").unwrap_err().message, "Enter an Outpost server URL.");
        assert_eq!(server_origin("nope").unwrap_err().message, "Invalid URL");
        assert!(server_origin(&format!("https://{}.example", "a".repeat(2048))).is_err());
    }

    #[test]
    fn app_links_name_a_server_and_optionally_a_session() {
        let origin = "https%3A%2F%2Foutpost.example.com";
        assert_eq!(
            parse_entry(&format!("outpost://server?origin={origin}")).unwrap(),
            Entry::server("https://outpost.example.com".into())
        );
        assert_eq!(
            parse_entry(&format!("outpost://server/?origin={origin}&account=a1")).unwrap(),
            Entry {
                server: "https://outpost.example.com".into(),
                account_id: Some("a1".into()),
                session: None
            }
        );
        assert_eq!(
            parse_entry(&format!(
                "outpost://server?origin={origin}&account=a1&target=m&session=s"
            ))
            .unwrap()
            .session,
            Some(SessionRef {
                server: "https://outpost.example.com".into(),
                account_id: "a1".into(),
                target_id: "m".into(),
                session_id: "s".into()
            })
        );
        let paired = random_uuid();
        let link = format!("outpost://server?origin={origin}&account=a1&target=m&session=s&server={paired}");
        let entry = parse_entry(&link).unwrap();
        assert_eq!(entry.server, "https://outpost.example.com");
        let session = entry.session.unwrap();
        assert_eq!(
            session.server,
            format!("https://outpost.example.com/?server={paired}")
        );
        assert_eq!(saved_session(&session.key()), Some(session));
        for value in [
            format!("outpost://server?origin={origin}&server={paired}"),
            format!("outpost://server?origin={origin}&account=a&target=m&session=s&server=bad"),
            format!("{link}&server={paired}"),
            format!("outpost://other?origin={origin}"),
            format!("outpost://server/path?origin={origin}"),
            format!("outpost://server?origin={origin}#x"),
            format!("outpost://server:1?origin={origin}"),
            format!("outpost://u@server?origin={origin}"),
            format!("outpost://server?origin={origin}&extra=1"),
            format!("outpost://server?origin={origin}&origin={origin}"),
            format!("outpost://server?origin={origin}&account=bad%20id"),
            format!("outpost://server?origin={origin}&target=m&session=s"),
            format!("outpost://server?origin={origin}&account=a&target=m"),
            format!("https://server?origin={origin}"),
            format!("outpost://server?origin={origin}{}", "a".repeat(4096)),
        ] {
            assert_eq!(parse_entry(&value).unwrap_err().message, "Invalid Outpost app link.", "{value}");
        }
        assert!(parse_entry("outpost://server?origin=http%3A%2F%2Fexample.com").is_err());
    }

    #[test]
    fn sign_in_callbacks_carry_a_state_and_a_code_or_denial() {
        let (state, code) = ("s".repeat(43), "c".repeat(43));
        assert_eq!(
            parse_login_callback(&format!("outpost://login/{state}/{code}")).unwrap(),
            (state.clone(), code)
        );
        assert_eq!(parse_login_callback(&format!("outpost://login/{state}/denied")).unwrap().1, "denied");
        for value in [
            format!("outpost://login/{state}/short"),
            format!("outpost://login/{state}"),
            "outpost://login/".into(),
        ] {
            assert_eq!(
                parse_login_callback(&value).unwrap_err().message,
                "Invalid Outpost sign-in callback."
            );
        }
    }

    #[test]
    fn launches_and_logins_are_checked() {
        let launch = json!({
            "server": "http://127.0.0.1:9", "accountId": "a", "targetId": "m", "sessionId": "s",
            "loginId": format!("desktop:{}", random_uuid()), "token": "abc.def", "title": "T",
        });
        let parsed = parse_launch(Some(launch.clone())).unwrap();
        assert_eq!(parsed.session.key(), r#"["http://127.0.0.1:9","a","m","s"]"#);
        for (field, value) in [
            ("token", json!("no-dot")),
            ("loginId", json!("desktop:short")),
            ("accountId", json!("a b")),
            ("title", json!(1)),
        ] {
            let mut bad = launch.clone();
            bad[field] = value;
            assert!(
                parse_launch(Some(bad)).unwrap_err().message.starts_with("Update the Outpost app"),
                "{field}"
            );
        }
        assert!(parse_launch(None).is_err());

        let login: Login =
            serde_json::from_value(json!({"account":{"id":"a","name":"N","email":null},"expiresAt":5}))
                .unwrap();
        assert!(login.valid());
        assert!(
            serde_json::from_value::<Login>(json!({"account":{"id":"a","name":"N"},"expiresAt":5})).is_err()
        );
        assert!(valid_app_token(&format!("op_app_{}", "a".repeat(43))));
        assert!(!valid_app_token(&format!("op_app_{}", "a".repeat(42))));
    }

    #[test]
    fn saved_tabs_name_sessions_by_their_key() {
        let key = r#"["https://outpost.example.com","a","m","s"]"#;
        assert_eq!(saved_session(key).unwrap().key(), key);
        assert_eq!(saved_session(r#"["https://outpost.example.com/","a","m","s"]"#), None);
        assert_eq!(saved_session(r#"["not a server","a","b","c"]"#), None);
        assert_eq!(saved_session(r#"["https://outpost.example.com","a","m"]"#), None);
        assert_eq!(saved_session("{"), None);
    }

    #[test]
    fn identifiers() {
        assert!(valid_uuid("11111111-2222-4333-8444-555555555555"));
        assert!(valid_uuid("AAAAAAAA-bbbb-4ccc-8ddd-eeeeeeeeeeee"));
        assert!(!valid_uuid("11111111-2222-4333-8444-55555555555"));
        assert!(valid_uuid(&random_uuid()));
        assert_eq!(random_proof().len(), 43);
        assert!(valid_proof(&challenge("verifier")));
        assert_eq!(js_length("界😀"), 3);
    }
}

//! The Terminal WebSocket v2 protocol between a pane and its server, backed by `outpost-protocol`.
use crate::ServiceError;
pub use outpost_protocol::{
    files::{
        MAX_IMAGE_BYTES, MAX_SAFE_FILE_SIZE, MAX_SESSION_FILES, MAX_UPLOAD_BYTES, PreviewKind,
        TERMINAL_FILE_CHUNK as FILE_CHUNK, image_problem, is_session_file_id as inline_image_id,
        is_valid_session_file_name as session_file_name,
    },
    terminal::{
        Checkpoint, CloseReason, MAX_INPUT_MESSAGE_BYTES as MAX_INPUT_MESSAGE,
        MAX_INPUT_QUEUE_BYTES as MAX_INPUT_QUEUE, MAX_PENDING_DELIVERIES, PendingDelivery,
        TERMINAL_PROTOCOL_VERSION as PROTOCOL_VERSION, valid_terminal_size,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// The largest message a server may send.
pub const MAX_MESSAGE: usize = 8 * 1024 * 1024;
pub const IMAGE_MEDIA_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// How long a connection waits at each step.
pub mod policy {
    use outpost_protocol::terminal::*;
    use std::time::Duration;
    pub const CLIENT_ATTACH: Duration = Duration::from_millis(CLIENT_ATTACH_TIMEOUT_MS);
    pub const HEARTBEAT: Duration = Duration::from_millis(HEARTBEAT_MS);
    pub const PROBE: Duration = Duration::from_millis(PROBE_TIMEOUT_MS);
    pub const WAKE_PROBE: Duration = Duration::from_millis(WAKE_PROBE_MS);
    pub const RETRY_MAX: Duration = Duration::from_millis(RETRY_MAX_MS);
    pub const STABLE: Duration = Duration::from_millis(STABLE_MS);
}

/// A request waits this long for its result, unless it says otherwise.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// A JSON number that is an integer, as `Number.isInteger` sees it.
pub fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0)
            .map(|f| f as i64)
    })
}

/// A terminal size the server accepts.
pub fn terminal_size(cols: &Value, rows: &Value) -> Option<(u16, u16)> {
    let (cols, rows) = (integer(cols)?, integer(rows)?);
    let (c, r) = (u16::try_from(cols).ok()?, u16::try_from(rows).ok()?);
    valid_terminal_size(c, r).then_some((c, r))
}

/// The length of a string as JavaScript counts it, in UTF-16 code units.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// A terminal launch or resume token: two base64url parts joined by a dot, at most 8 KiB.
pub fn valid_terminal_token(token: &str) -> bool {
    let word = |part: &str| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    token.len() <= 8192 && token.split_once('.').is_some_and(|(a, b)| word(a) && word(b))
}

/// A fresh request or transfer ID (UUID v4).
pub fn uuid() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system has randomness");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// A random number in [0, 1), for spreading reconnects.
pub fn random() -> f64 {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("the system has randomness");
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}

/// A pane's connection state, as its `connection` events report.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ConnectionState {
    Connecting,
    Connected,
    Reconnecting { attempt: u32, message: String },
    Closed { reason: CloseReason, message: String },
}

/// What a session's turn is doing.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionActivity {
    pub state: String,
    pub blocked_kind: Option<String>,
    pub progress: Option<u8>,
    pub updated_at: Option<String>,
    pub completion_id: Option<String>,
    pub detail: Option<String>,
    pub observation: String,
    pub observed_at: Option<String>,
}

/// An activity report, bounded and validated; None when invalid.
pub fn parse_activity(value: &Value) -> Option<SessionActivity> {
    let item = value.as_object()?;
    let field = |name: &str| item.get(name);
    let nullable_text = |name: &str, limit: usize| match field(name)? {
        Value::Null => Some(None),
        Value::String(text) if utf16_len(text) <= limit => Some(Some(text.clone())),
        _ => None,
    };
    let state = field("state")?.as_str()?;
    if !["working", "waiting", "idle", "finished", "error", "unknown"].contains(&state) {
        return None;
    }
    let blocked_kind = match field("blockedKind")? {
        Value::Null => None,
        Value::String(kind)
            if state == "waiting" && ["permission", "question", "auth"].contains(&kind.as_str()) =>
        {
            Some(kind.clone())
        }
        _ => return None,
    };
    let progress = match field("progress")? {
        Value::Null => None,
        value if state == "working" || state == "waiting" => {
            Some(u8::try_from(integer(value)?).ok().filter(|p| *p <= 100)?)
        }
        _ => return None,
    };
    let observation = field("observation")?.as_str()?;
    if observation != "current" && observation != "unavailable" {
        return None;
    }
    let observed_at = nullable_text("observedAt", 64)?;
    let updated_at = nullable_text("updatedAt", 64)?;
    let completion_id = match field("completionId")? {
        Value::Null => None,
        Value::String(id)
            if id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Some(id.clone())
        }
        _ => return None,
    };
    let detail = match field("detail")? {
        Value::Null => None,
        Value::String(detail) => Some(truncate_utf16(detail, 4096)),
        _ => return None,
    };
    if (state == "finished") != completion_id.is_some()
        || (observation == "unavailable" && (state != "unknown" || observed_at.is_some()))
    {
        return None;
    }
    Some(SessionActivity {
        state: state.into(),
        blocked_kind,
        progress,
        updated_at,
        completion_id,
        detail,
        observation: observation.into(),
        observed_at,
    })
}

fn truncate_utf16(text: &str, limit: usize) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= limit
        })
        .collect()
}

/// A file a session keeps: published by its agent, sent to it, or uploaded to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionFile {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub size: u64,
    pub media_type: String,
    pub source: String,
}

impl SessionFile {
    pub fn previewable(&self) -> bool {
        IMAGE_MEDIA_TYPES.contains(&self.media_type.as_str())
    }
}

/// How the file viewer previews a file (`outpost_protocol::files::preview_kind`).
pub fn preview_kind_of(name: &str, media_type: &str) -> Option<PreviewKind> {
    use outpost_protocol::files::StoredMediaType;
    let stored = match media_type {
        "image/png" => StoredMediaType::Png,
        "image/jpeg" => StoredMediaType::Jpeg,
        "image/gif" => StoredMediaType::Gif,
        "image/webp" => StoredMediaType::Webp,
        _ => StoredMediaType::OctetStream,
    };
    outpost_protocol::files::preview_kind(name, stored)
}

pub fn preview_limit_of(kind: PreviewKind) -> u64 {
    outpost_protocol::files::preview_limit(kind)
}

/// Session file metadata validation.
pub fn parse_session_file(value: &Value) -> Result<SessionFile, ServiceError> {
    let invalid = || ServiceError::new("Invalid session file metadata.");
    let file: SessionFile = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    let valid = inline_image_id(&file.id)
        && session_file_name(&file.name)
        && chrono::DateTime::parse_from_rfc3339(&file.created_at).is_ok()
        && file.size <= MAX_SAFE_FILE_SIZE
        && (file.media_type == "application/octet-stream" || file.previewable())
        && ["published", "received", "uploaded"].contains(&file.source.as_str());
    if valid { Ok(file) } else { Err(invalid()) }
}

/// Queued terminal delivery metadata validation.
pub fn parse_pending_delivery(value: &Value) -> Result<PendingDelivery, ServiceError> {
    let invalid = || ServiceError::new("Invalid pending message.");
    let item: PendingDelivery = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    let valid = outpost_protocol::validate::is_key_id(&item.key)
        && item.text.len() <= MAX_INPUT_MESSAGE;
    if valid { Ok(item) } else { Err(invalid()) }
}

/// Why a file cannot be uploaded.
pub fn upload_problem(name: &str, size: u64) -> Option<String> {
    if size > MAX_UPLOAD_BYTES {
        return Some(format!("{name} is larger than 512 MiB."));
    }
    (!session_file_name(name))
        .then(|| format!("Outpost cannot store a file named {name}. Rename it and try again."))
}

/// One shell word, unquoted when a shell would read it unchanged.
pub fn shell_word(value: &str) -> String {
    if matches!(value.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()) {
        return format!("'{}'", value.replace('\'', "''"));
    }
    let plain = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./~:@%+=,-".contains(&b));
    if plain { value.into() } else { format!("'{}'", value.replace('\'', "'\\''")) }
}

/// The URL a session's `browser.open` signal asks to open.
pub fn browser_url(payload: &Value) -> Result<String, ServiceError> {
    let url = payload
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("url"))
        .and_then(Value::as_str)
        .filter(|url| {
            utf16_len(url) <= 8192 && !url.chars().any(|c| (c as u32) <= 32 || c == '\u{7f}')
        })
        .ok_or_else(|| ServiceError::new("Expected a browser URL."))?;
    let url = url::Url::parse(url).map_err(|_| ServiceError::new("Invalid URL"))?;
    if !["https", "http"].contains(&url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ServiceError::new("Browser links must use HTTP or HTTPS without credentials."));
    }
    Ok(url.into())
}

/// A server's `hello`: the session and machine a connection reached, and its resume token.
#[derive(Debug)]
pub struct Hello {
    pub resume: String,
    pub title: String,
    pub tool: String,
    pub machine: String,
}

/// The result of a request (`result` with the request's ID).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Reply {
    pub ok: bool,
    pub message: Option<String>,
    pub chunk: Option<String>,
    pub size: Option<Value>,
    pub mime: Option<String>,
    pub files: Option<Value>,
    pub deliveries: Option<Value>,
    pub delivery: Option<String>,
    pub file: Option<Value>,
    pub path: Option<String>,
}

impl Reply {
    pub fn check(self, fallback: &str) -> Result<Self, ServiceError> {
        if self.ok {
            return Ok(self);
        }
        Err(ServiceError::new(
            self.message
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| fallback.into()),
        ))
    }
}

/// A text message from the server. Unknown types are ignored, as the protocol allows.
#[derive(Debug)]
pub enum Server {
    Hello(Hello),
    Ready,
    Restore(Checkpoint),
    Geometry { cols: u16, rows: u16 },
    Clear,
    Activity(SessionActivity),
    Deliveries { waiting: u64, reason: Option<String> },
    Result(String, Box<Reply>),
    Signal(String, Value),
    Closed(CloseReason, String),
    Other,
}

/// Parse a server WebSocket JSON text frame, or None when invalid.
pub fn parse_server(text: &str) -> Option<Server> {
    let Value::Object(message) = serde_json::from_str(text).ok()? else {
        return None;
    };
    let kind = message.get("type")?.as_str()?;
    let text_of = |value: &Value, limit: usize| {
        value
            .as_str()
            .filter(|t| utf16_len(t) <= limit)
            .map(str::to_owned)
    };
    Some(match kind {
        "hello" => {
            let resume = message
                .get("resume")?
                .as_str()
                .filter(|t| valid_terminal_token(t))?
                .to_owned();
            let session = message.get("session")?;
            let target = message.get("target")?;
            session.get("id")?.as_str()?;
            target.get("id")?.as_str()?;
            let tool = text_of(session.get("tool")?, 64)?;
            Server::Hello(Hello {
                resume,
                title: text_of(session.get("name")?, 512)?,
                tool,
                machine: text_of(target.get("name")?, 256)?,
            })
        }
        "ready" => Server::Ready,
        "restore" => {
            let checkpoint: Checkpoint =
                serde_json::from_value(message.get("checkpoint")?.clone()).ok()?;
            Server::Restore(checkpoint)
        }
        "geometry" => {
            let (cols, rows) = terminal_size(message.get("cols")?, message.get("rows")?)?;
            Server::Geometry { cols, rows }
        }
        "clear" => Server::Clear,
        "activity" => Server::Activity(parse_activity(message.get("activity")?)?),
        "deliveries" => {
            let waiting = message.get("waiting")?.as_u64()?;
            let reason = message
                .get("reason")
                .and_then(Value::as_str)
                .filter(|r| matches!(*r, "manual" | "busy" | "draft" | "typing"))
                .map(str::to_owned);
            Server::Deliveries { waiting, reason }
        }
        "result" => {
            let id = message.get("id")?.as_str()?.to_owned();
            message.get("ok")?.as_bool()?;
            Server::Result(id, Box::new(serde_json::from_value(Value::Object(message)).ok()?))
        }
        "signal" => {
            let signal = message.get("signal")?;
            let kind = signal.get("type")?.as_str()?.to_owned();
            Server::Signal(kind, signal.get("payload").cloned().unwrap_or(Value::Null))
        }
        "closed" => Server::Closed(
            serde_json::from_value(message.get("reason")?.clone()).ok()?,
            message.get("message")?.as_str()?.to_owned(),
        ),
        _ => Server::Other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requests_and_shell_words_are_well_formed() {
        let id = uuid();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(uuid(), id);
        assert_eq!(shell_word("/home/me/file.txt"), "/home/me/file.txt");
        assert_eq!(shell_word("it's here"), r"'it'\''s here'");
        assert_eq!(shell_word(""), "''");
        assert!(valid_terminal_token("fixture.resume"));
        assert!(
            !valid_terminal_token("no-dot")
                && !valid_terminal_token("a.b.c")
                && !valid_terminal_token(".b")
        );
        assert_eq!(terminal_size(&json!(80), &json!(24)), Some((80, 24)));
        assert_eq!(terminal_size(&json!(80.0), &json!(24)), Some((80, 24)));
        assert_eq!(terminal_size(&json!(1), &json!(24)), None);
        assert_eq!(terminal_size(&json!(80.5), &json!(24)), None);
    }

    #[test]
    fn activity_is_bounded_and_consistent() {
        let finished = json!({"state":"finished","blockedKind":null,"progress":null,"updatedAt":null,
            "completionId":"c".repeat(64),"detail":"x".repeat(5000),"observation":"current","observedAt":null});
        let parsed = parse_activity(&finished).unwrap();
        assert_eq!(parsed.detail.unwrap().len(), 4096);
        let mut no_id = finished.clone();
        no_id["completionId"] = Value::Null;
        assert!(parse_activity(&no_id).is_none(), "a finished turn has a completion");
        let mut missing = finished.clone();
        missing.as_object_mut().unwrap().remove("blockedKind");
        assert!(parse_activity(&missing).is_none());
        let waiting = json!({"state":"waiting","blockedKind":"permission","progress":40,"updatedAt":null,
            "completionId":null,"detail":null,"observation":"current","observedAt":"now"});
        assert_eq!(parse_activity(&waiting).unwrap().progress, Some(40));
        let mut idle = waiting.clone();
        idle["state"] = json!("idle");
        assert!(parse_activity(&idle).is_none(), "only a waiting turn says what it needs");
    }

    #[test]
    fn a_preview_kind_comes_from_the_image_type_or_the_document_name() {
        assert_eq!(preview_kind_of("chart.bin", "image/webp"), Some(PreviewKind::Image));
        assert_eq!(
            preview_kind_of("notes.MD", "application/octet-stream"),
            Some(PreviewKind::Markdown)
        );
        assert_eq!(
            preview_kind_of("log.txt", "application/octet-stream"),
            Some(PreviewKind::Text)
        );
        assert_eq!(
            preview_kind_of("report.pdf", "application/octet-stream"),
            Some(PreviewKind::Pdf)
        );
        assert_eq!(
            preview_kind_of("page.htm", "application/octet-stream"),
            Some(PreviewKind::Html)
        );
        for name in ["archive.zip", "README", "trailing.", "constructor"] {
            assert_eq!(preview_kind_of(name, "application/octet-stream"), None, "{name}");
        }
        assert_eq!(preview_limit_of(PreviewKind::Text), 2 * 1024 * 1024);
        assert_eq!(preview_limit_of(PreviewKind::Html), 32 * 1024 * 1024);
    }

    #[test]
    fn session_files_and_links_are_checked() {
        let file = json!({"id":"f".repeat(32),"name":"sample.png","createdAt":"2026-12-01T00:00:00.000Z",
            "size":10,"mediaType":"image/png","source":"published"});
        assert!(parse_session_file(&file).unwrap().previewable());
        for (key, value) in [
            ("name", json!("..")),
            ("name", json!("a/b")),
            ("createdAt", json!("yesterday")),
            ("mediaType", json!("text/html")),
            ("size", json!(-1)),
            ("extra", json!(1)),
        ] {
            let mut bad = file.clone();
            bad[key] = value;
            assert_eq!(
                parse_session_file(&bad).unwrap_err().message,
                "Invalid session file metadata."
            );
        }
        assert_eq!(
            browser_url(&json!({"url":"https://example.com/a b"})).unwrap_err().message,
            "Expected a browser URL."
        );
        assert_eq!(browser_url(&json!({"url":"https://example.com"})).unwrap(), "https://example.com/");
        assert!(browser_url(&json!({"url":"https://me:pw@example.com"})).is_err());
        assert!(browser_url(&json!({"url":"file:///etc/passwd"})).is_err());
        assert!(browser_url(&json!({"url":"https://example.com","x":1})).is_err());
        assert_eq!(
            upload_problem("a\nb", 1).unwrap(),
            "Outpost cannot store a file named a\nb. Rename it and try again."
        );
        assert_eq!(
            image_problem("image/svg+xml", 3),
            Some("Only PNG, JPEG, GIF, and WebP images can be pasted.")
        );
    }

    #[test]
    fn server_messages_are_validated() {
        let hello = r#"{"type":"hello","resume":"a.b","session":{"id":"s","name":"Fixture","tool":"codex"},"target":{"id":"m","name":"Main"}}"#;
        assert!(matches!(
            parse_server(hello),
            Some(Server::Hello(h)) if h.title == "Fixture" && h.machine == "Main"
        ));
        assert!(parse_server(&hello.replace("\"codex\"", "7")).is_none());
        assert!(parse_server(r#"{"type":"closed","reason":"later","message":""}"#).is_none());
        assert!(matches!(parse_server(r#"{"type":"future"}"#), Some(Server::Other)));
        assert!(parse_server("[]").is_none() && parse_server(r#"{"type":1}"#).is_none());
        let Some(Server::Result(id, reply)) = parse_server(r#"{"type":"result","id":"r","ok":false}"#) else {
            panic!("a result")
        };
        assert_eq!(id, "r");
        assert_eq!(
            reply.check("Could not list session files.").unwrap_err().message,
            "Could not list session files."
        );
        assert!(matches!(
            parse_server(r#"{"type":"deliveries","waiting":2,"reason":"typing"}"#),
            Some(Server::Deliveries { waiting: 2, ref reason }) if reason.as_deref() == Some("typing")
        ));
        assert!(matches!(
            parse_server(r#"{"type":"deliveries","waiting":1}"#),
            Some(Server::Deliveries { waiting: 1, reason: None })
        ));
        assert!(matches!(
            parse_server(r#"{"type":"deliveries","waiting":1,"reason":"unknown"}"#),
            Some(Server::Deliveries { waiting: 1, reason: None })
        ));
    }
}

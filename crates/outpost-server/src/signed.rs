//! Purpose-bound HMAC-SHA256 tokens (`Signer`), terminal `ConnectTokens`, and `FileViews`.

use crate::auth::{GrantScope, Owner};
use crate::error::{ServerError, ServerResult};
use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use outpost_protocol::files::{preview_kind, preview_limit, PreviewKind, SessionFile};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::collections::HashMap;
use subtle::ConstantTimeEq;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

pub fn now_iso() -> String {
    jiff::Timestamp::now().to_string()
}

/// Purpose-bound HMAC-SHA256 `base64url(json).base64url(mac)` signer with single-use replay table.
pub struct Signer {
    secret: String,
    purpose: &'static str,
    max_length: usize,
    used: Mutex<HashMap<String, i64>>,
}

impl Signer {
    pub fn new(secret: impl Into<String>, purpose: &'static str, max_length: usize) -> Self {
        Self {
            secret: secret.into(),
            purpose,
            max_length,
            used: Mutex::new(HashMap::new()),
        }
    }

    fn sign(&self, data: &str) -> String {
        let mut mac =
            HmacSha256::new_from_slice(self.secret.as_bytes()).expect("HMAC accepts any key size");
        mac.update(self.purpose.as_bytes());
        mac.update(b":");
        mac.update(data.as_bytes());
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    pub fn seal(&self, payload: &Value) -> String {
        let raw = serde_json::to_vec(payload).expect("serialize token payload");
        let data = URL_SAFE_NO_PAD.encode(raw);
        let sig = self.sign(&data);
        format!("{data}.{sig}")
    }

    pub fn open(&self, token: &str) -> Option<Map<String, Value>> {
        if token.len() > self.max_length {
            return None;
        }
        let mut parts = token.split('.');
        let data = parts.next()?;
        let sig = parts.next()?;
        if data.is_empty() || sig.is_empty() || parts.next().is_some() {
            return None;
        }
        let expected = self.sign(data);
        if expected.len() != sig.len() || !bool::from(expected.as_bytes().ct_eq(sig.as_bytes())) {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(data).ok()?;
        match serde_json::from_slice::<Value>(&bytes).ok()? {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    /// Record a single-use token ID until `expires_ms`; returns `false` if already redeemed.
    pub fn once(&self, id: &str, expires_ms: i64) -> bool {
        let now = now_ms();
        let mut used = self.used.lock();
        used.retain(|_, until| *until > now);
        if used.contains_key(id) {
            return false;
        }
        used.insert(id.to_owned(), expires_ms);
        true
    }
}

fn non_empty_short(val: Option<&Value>) -> Option<String> {
    let s = val?.as_str()?;
    (!s.is_empty() && s.len() <= 128).then(|| s.to_owned())
}

// ------------------------------------------------------------------------------------------------
// Terminal ConnectTokens (launch + resume)
// ------------------------------------------------------------------------------------------------

const LAUNCH_LIFETIME_MS: i64 = 5 * 60_000;
const RESUME_LIFETIME_MS: i64 = 30 * 24 * 60 * 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalGrant {
    pub owner: Owner,
    pub target_id: String,
    pub session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectTokenKind {
    Launch,
    Resume,
}

#[derive(Debug, Clone)]
pub struct RedeemedConnectToken {
    pub id: String,
    pub kind: ConnectTokenKind,
    pub grant: TerminalGrant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalLaunchToken {
    pub id: String,
    pub expires_at: String,
    pub token: String,
}

pub struct ConnectTokens {
    signer: Signer,
}

impl ConnectTokens {
    pub fn new(secret: impl Into<String>) -> Self {
        Self { signer: Signer::new(secret, "outpost-terminal", 8192) }
    }

    pub fn issue(&self, grant: &TerminalGrant) -> TerminalLaunchToken {
        let id = Uuid::new_v4().to_string();
        let expires = now_ms() + LAUNCH_LIFETIME_MS;
        let expires_at = jiff::Timestamp::from_millisecond(expires)
            .map(|t| t.to_string())
            .unwrap_or_else(|_| now_iso());
        let token = self.signer.seal(&json!({
            "v": 2,
            "k": "launch",
            "i": id,
            "u": grant.owner.user_id,
            "l": grant.owner.login_id,
            "t": grant.target_id,
            "s": grant.session_id,
            "e": expires,
        }));
        TerminalLaunchToken { id, expires_at, token }
    }

    pub fn resume(&self, id: &str, grant: &TerminalGrant) -> String {
        let expires = now_ms() + RESUME_LIFETIME_MS;
        self.signer.seal(&json!({
            "v": 2,
            "k": "resume",
            "i": id,
            "u": grant.owner.user_id,
            "l": grant.owner.login_id,
            "t": grant.target_id,
            "s": grant.session_id,
            "e": expires,
        }))
    }

    fn verify(&self, token: &str) -> Option<(String, ConnectTokenKind, i64, TerminalGrant)> {
        let p = self.signer.open(token)?;
        if p.get("v").and_then(Value::as_u64) != Some(2) {
            return None;
        }
        let kind = match p.get("k").and_then(Value::as_str)? {
            "launch" => ConnectTokenKind::Launch,
            "resume" => ConnectTokenKind::Resume,
            _ => return None,
        };
        let id = non_empty_short(p.get("i"))?;
        let user_id = non_empty_short(p.get("u"))?;
        let login_id = non_empty_short(p.get("l"))?;
        let target_id = non_empty_short(p.get("t"))?;
        let session_id = non_empty_short(p.get("s"))?;
        let expires = p.get("e").and_then(Value::as_i64)?;
        if expires <= now_ms() {
            return None;
        }
        Some((
            id,
            kind,
            expires,
            TerminalGrant {
                owner: Owner { user_id, login_id },
                target_id,
                session_id,
            },
        ))
    }

    pub(crate) fn redeem(&self, token: &str, scope: &GrantScope) -> Option<RedeemedConnectToken> {
        self.redeem_matching(token, |_, grant| scope.permits(&grant.owner))
    }

    pub(crate) fn activate(&self, token: &str, expected: &TerminalGrant) -> bool {
        self.redeem_matching(token, |kind, grant| {
            kind == ConnectTokenKind::Launch && grant == expected
        })
        .is_some()
    }

    fn redeem_matching(
        &self,
        token: &str,
        matches: impl FnOnce(ConnectTokenKind, &TerminalGrant) -> bool,
    ) -> Option<RedeemedConnectToken> {
        let (id, kind, expires, grant) = self.verify(token)?;
        if !matches(kind, &grant) {
            return None;
        }
        if kind == ConnectTokenKind::Launch && !self.signer.once(&id, expires) {
            return None;
        }
        Some(RedeemedConnectToken { id, kind, grant })
    }
}

// ------------------------------------------------------------------------------------------------
// Signed links for previews and browser downloads
// ------------------------------------------------------------------------------------------------

const VIEW_LIFETIME_MS: i64 = 10 * 60_000;
pub(crate) const PAGE_SANDBOX: &str =
    "allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewedFile {
    Session { target_id: String, session_id: String, file_id: String },
    Channel { channel_id: String, file_id: String },
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileAction {
    View,
    Download,
}

pub struct FileViews {
    previews: Signer,
    downloads: Signer,
}

impl FileViews {
    pub fn new(secret: impl Into<String>) -> Self {
        let secret = secret.into();
        Self {
            previews: Signer::new(secret.clone(), "outpost-file-view", 2048),
            downloads: Signer::new(secret, "outpost-file-download", 2048),
        }
    }

    pub fn url(&self, owner: &Owner, file: &ViewedFile, action: FileAction) -> String {
        // Downloads only need time to start. A preview URL must never authorize a download.
        let (signer, path, lifetime) = match action {
            FileAction::View => (&self.previews, "/api/file-views", VIEW_LIFETIME_MS),
            FileAction::Download => (&self.downloads, "/api/chat/downloads", 60_000),
        };
        let expires = now_ms() + lifetime;
        let payload = match file {
            ViewedFile::Session { target_id, session_id, file_id } => json!({
                "v": 1,
                "u": owner.user_id,
                "l": owner.login_id,
                "targetId": target_id,
                "sessionId": session_id,
                "fileId": file_id,
                "e": expires,
            }),
            ViewedFile::Channel { channel_id, file_id } => json!({
                "v": 1,
                "u": owner.user_id,
                "l": owner.login_id,
                "channelId": channel_id,
                "fileId": file_id,
                "e": expires,
            }),
        };
        format!("{path}/{}", signer.seal(&payload))
    }

    pub fn open(&self, token: &str, action: FileAction) -> Option<(Owner, ViewedFile)> {
        let p = match action {
            FileAction::View => self.previews.open(token)?,
            FileAction::Download => self.downloads.open(token)?,
        };
        if p.get("v").and_then(Value::as_u64) != Some(1) {
            return None;
        }
        let user_id = non_empty_short(p.get("u"))?;
        let login_id = non_empty_short(p.get("l"))?;
        let file_id = non_empty_short(p.get("fileId"))?;
        let expires = p.get("e").and_then(Value::as_i64)?;
        if expires <= now_ms() {
            return None;
        }
        let owner = Owner { user_id, login_id };
        if let Some(channel_id) = non_empty_short(p.get("channelId")) {
            return Some((owner, ViewedFile::Channel { channel_id, file_id }));
        }
        let target_id = non_empty_short(p.get("targetId"))?;
        let session_id = non_empty_short(p.get("sessionId"))?;
        Some((owner, ViewedFile::Session { target_id, session_id, file_id }))
    }
}

/// Inject `<base target="_blank">` after any leading UTF-8 BOM + `<!doctype ...>` so links
/// inside sandboxed HTML previews open in a new tab instead of navigating the frame.
pub fn framed_page(html: &[u8]) -> Vec<u8> {
    let head_len = html.len().min(1024);
    let head = &html[..head_len];
    let mut pos = if head.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
    while pos < head.len() && head[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let insert_at = if head[pos..].len() >= 9
        && head[pos..pos + 9].eq_ignore_ascii_case(b"<!doctype")
        && let Some(gt) = head[pos..].iter().position(|&b| b == b'>')
    {
        pos + gt + 1
    } else {
        0
    };
    let tag = b"<base target=\"_blank\">";
    let mut out = Vec::with_capacity(html.len() + tag.len());
    out.extend_from_slice(&html[..insert_at]);
    out.extend_from_slice(tag);
    out.extend_from_slice(&html[insert_at..]);
    out
}

pub fn encode_rfc5987_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.as_bytes() {
        let ok = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if ok {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Build an inline HTTP response for an HTML (sandboxed) or PDF file preview.
pub fn build_file_view_response(file: &SessionFile, bytes: Vec<u8>) -> ServerResult<Response> {
    let kind = preview_kind(&file.name, file.media_type);
    if kind != Some(PreviewKind::Html) && kind != Some(PreviewKind::Pdf) {
        return Err(ServerError::unsupported_media_type("This file has no page preview."));
    }
    let kind = kind.unwrap();
    if bytes.len() as u64 > preview_limit(kind) {
        return Err(ServerError::payload_too_large("This file is too large to preview."));
    }
    let encoded_name = encode_rfc5987_filename(&file.name);
    let disp = format!("inline; filename*=UTF-8''{encoded_name}");

    let (content_type, csp, body) = if kind == PreviewKind::Pdf {
        ("application/pdf", "frame-ancestors 'self'".to_owned(), bytes)
    } else {
        (
            "text/html; charset=utf-8",
            format!("sandbox {PAGE_SANDBOX}; frame-ancestors 'self'"),
            framed_page(&bytes),
        )
    };

    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(v) = HeaderValue::from_str(&disp) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    if let Ok(v) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_tokens_single_use_and_resume() {
        let tokens = ConnectTokens::new("0123456789abcdef0123456789abcdef");
        let grant = TerminalGrant {
            owner: Owner { user_id: "local".into(), login_id: "local".into() },
            target_id: "t1".into(),
            session_id: "s1".into(),
        };
        let issued = tokens.issue(&grant);
        let direct = GrantScope(None);
        let first = tokens.redeem(&issued.token, &direct).expect("first redeem succeeds");
        assert_eq!(first.kind, ConnectTokenKind::Launch);
        assert_eq!(first.grant, grant);
        assert!(tokens.redeem(&issued.token, &direct).is_none(), "single-use launch cannot replay");

        let res = tokens.resume(&first.id, &grant);
        assert!(tokens.redeem(&res, &direct).is_some());
        assert!(tokens.redeem(&res, &direct).is_some(), "resume token is reusable");
        assert!(!tokens.activate(&res, &grant), "activate requires launch token");
    }

    #[test]
    fn launches_and_resumes_cannot_cross_pairings_or_logins() {
        let tokens = ConnectTokens::new("scope-test");
        let owner = |server, login| Owner::gateway("local".into(), server, login);
        let grant = TerminalGrant {
            owner: owner("work", "alex"),
            target_id: "t1".into(),
            session_id: "s1".into(),
        };
        let direct = GrantScope(None);
        let bound = GrantScope(Some(grant.owner.clone()));
        let launch = tokens.issue(&grant);
        let resume = tokens.resume(&launch.id, &grant);
        for token in [&launch.token, &resume] {
            for scope in [
                &direct,
                &GrantScope(Some(owner("home", "alex"))),
                &GrantScope(Some(owner("work", "other"))),
            ] {
                assert!(tokens.redeem(token, scope).is_none());
            }
            assert!(tokens.redeem(token, &bound).is_some());
        }
        assert!(tokens.redeem(&launch.token, &bound).is_none());
        assert!(tokens.redeem(&resume, &bound).is_some());
        let local = tokens.issue(&TerminalGrant { owner: Owner::local(), ..grant });
        assert!(tokens.redeem(&local.token, &bound).is_none());
        assert!(tokens.redeem(&local.token, &direct).is_some());
    }

    #[test]
    fn file_links_only_authorize_the_intended_action_and_file() {
        let links = FileViews::new("test-secret");
        let owner = Owner::local();
        let file = ViewedFile::Channel { channel_id: "channel".into(), file_id: "f".repeat(32) };
        for (action, other) in [
            (FileAction::View, FileAction::Download),
            (FileAction::Download, FileAction::View),
        ] {
            let url = links.url(&owner, &file, action);
            let token = url.rsplit('/').next().unwrap();
            assert_eq!(links.open(token, action), Some((owner.clone(), file.clone())));
            assert!(links.open(token, other).is_none());
        }
    }

    #[test]
    fn framed_page_inserts_base_after_doctype() {
        let html = b"<!DOCTYPE html><html><body>hi</body></html>";
        let out = String::from_utf8(framed_page(html)).unwrap();
        assert_eq!(out, "<!DOCTYPE html><base target=\"_blank\"><html><body>hi</body></html>");
    }
}

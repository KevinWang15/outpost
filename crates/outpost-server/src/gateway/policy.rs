//! A fixed administrator policy and the live set of paired personal servers.
//! The SQLite writer serializes enrollment and revocation, including publication
//! to the in-memory index. A stale tunnel cannot reattach after removal.
use crate::{
    auth::Owner,
    db::{ServerDb, random_token_b64url, sha256_b64url},
    error::{ServerError, ServerResult},
    rate_limit::RateLimit,
    signed::now_ms,
};
use anyhow::Result;
use axum::http::HeaderMap;
use outpost_protocol::validate::{is_base64url_43, is_valid_name};
use parking_lot::Mutex;
use rusqlite::params;
use semver::Version;
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(super) const VERSION_HEADER: &str = "x-outpost-version";
pub(super) const SERVER_HEADER: &str = "x-outpost-server";
pub(super) const REVISION_HEADER: &str = "x-outpost-revision";
const TTL: Duration = Duration::from_secs(300);

pub(super) fn single<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

pub(super) fn version(value: &str) -> Option<Version> {
    (value.len() <= 64).then(|| Version::parse(value).ok()).flatten()
}

pub(super) struct Policy {
    pub minimum: Option<Version>,
    pub notice: Option<String>,
    db: ServerDb,
    servers: Mutex<HashMap<String, Arc<Workstation>>>,
    pending: Mutex<HashMap<String, Invitation>>,
    limits: RateLimit,
}

#[derive(Clone)]
struct Invitation {
    owner: Owner,
    email: String,
    expires: Instant,
}

pub(super) struct Workstation {
    pub id: String,
    account: String,
    name: String,
    credential_hash: String,
    pub state: Mutex<ServerState>,
    last_browser: Mutex<Option<Version>>,
    revoked: CancellationToken,
}

#[derive(Serialize)]
pub(super) struct ServerInfo {
    id: String,
    name: String,
    revision: String,
    acknowledged: bool,
    online: bool,
    terminal: bool,
}

// One lock couples the published permissions, consent and the tunnel they
// authorize. A temporary disconnect preserves the last confirmed permissions.
pub(super) struct ServerState {
    pub status: Status,
    pub revision: Uuid,
    pub terminal: bool,
    pub acknowledged: bool,
}

pub(super) enum Status {
    Offline,
    Outdated(Version),
    Connected(Arc<Link>),
}

pub(super) struct Link {
    pub version: Version,
    pub terminal: bool,
    pub sender: hyper::client::conn::http2::SendRequest<axum::body::Body>,
    pub closed: CancellationToken,
}

impl Policy {
    pub fn minimum(value: &str) -> Result<Option<Version>> {
        match value {
            "none" => Ok(None),
            s => Ok(Some(version(s).ok_or_else(|| anyhow::anyhow!("invalid minimumVersion"))?)),
        }
    }

    pub fn open(minimum: &str, db: ServerDb, notice: Option<String>) -> Result<Self> {
        let minimum = Self::minimum(minimum)?;
        let servers = db.write_sync(|c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS gateway_servers (
                id TEXT PRIMARY KEY, account TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                name TEXT NOT NULL, credential_hash TEXT NOT NULL UNIQUE, UNIQUE(account, name)
            )",
            )?;
            let mut query =
                c.prepare("SELECT id,account,name,credential_hash FROM gateway_servers")?;
            let rows = query.query_map([], |r| {
                let ws = Workstation::new(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                Ok((ws.id.clone(), Arc::new(ws)))
            })?;
            Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
        })?;
        Ok(Self {
            minimum,
            notice,
            db,
            servers: Mutex::new(servers),
            pending: Mutex::default(),
            limits: RateLimit::new(),
        })
    }

    pub fn servers(&self, account: &str) -> Vec<ServerInfo> {
        let mut list: Vec<_> = self
            .servers
            .lock()
            .values()
            .filter(|ws| ws.account == account)
            .map(|ws| {
                let state = ws.state.lock();
                ServerInfo {
                    id: ws.id.clone(),
                    name: ws.name.clone(),
                    revision: state.revision.to_string(),
                    acknowledged: state.acknowledged,
                    online: matches!(state.status, Status::Connected(_)),
                    terminal: state.terminal,
                }
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    pub fn owned(&self, account: &str, id: &str) -> Option<Arc<Workstation>> {
        self.servers.lock().get(id).filter(|ws| ws.account == account).cloned()
    }

    pub fn authenticate(&self, id: &str, secret: &str) -> Option<Arc<Workstation>> {
        let ws = self.servers.lock().get(id)?.clone();
        let hash = sha256_b64url(secret.as_bytes());
        bool::from(ws.credential_hash.as_bytes().ct_eq(hash.as_bytes())).then_some(ws)
    }

    pub fn invite(&self, owner: Owner, email: String) -> ServerResult<String> {
        self.limits.consume(&owner.user_id, 20)?;
        let token = random_token_b64url();
        let now = Instant::now();
        let mut pending = self.pending.lock();
        pending.retain(|_, i| i.expires > now && i.owner.user_id != owner.user_id);
        if pending.len() >= 4096 {
            return Err(ServerError::too_many_requests(
                "Too many pending connections. Try again later.",
            ));
        }
        pending.insert(
            sha256_b64url(token.as_bytes()),
            Invitation { owner, email, expires: now + TTL },
        );
        Ok(token)
    }

    pub fn preview(&self, digest: &str) -> Option<String> {
        let invite = self.pending.lock().get(digest).cloned()?;
        (invite.expires > Instant::now()
            && self.db.web_session_active_sync(&invite.owner.user_id, &invite.owner.login_id))
        .then_some(invite.email)
    }

    pub async fn register(
        self: &Arc<Self>,
        digest: &str,
        name: String,
        credential_hash: String,
    ) -> ServerResult<String> {
        if !is_valid_name(&name) || name.trim() != name || !is_base64url_43(&credential_hash) {
            return Err(ServerError::bad_request("Invalid server name or credential."));
        }
        let invalid = || ServerError::forbidden("Get a new pairing token from the Gateway.");
        // Only one redeemer can take the invitation, even across simultaneous tunnels.
        let invite = self.pending.lock().remove(digest).ok_or_else(invalid)?;
        let policy = self.clone();
        self.db
            .write(move |db| {
                let owner = invite.owner;
                let id = Uuid::new_v4().to_string();
                if invite.expires <= Instant::now() {
                    return Err(invalid());
                }
                let created = db
                    .execute(
                        "INSERT INTO gateway_servers(id, account, name, credential_hash)
               SELECT ?1, ?2, ?3, ?4 FROM web_sessions s JOIN users u ON u.id=s.user_id
               WHERE s.id=?5 AND s.user_id=?2 AND s.expires_at>?6 AND u.verified_at IS NOT NULL",
                        params![id, owner.user_id, name, credential_hash, owner.login_id, now_ms()],
                    )
                    .map_err(|e| match e.sqlite_error_code() {
                        Some(rusqlite::ErrorCode::ConstraintViolation) => {
                            ServerError::conflict("Server name already in use.")
                        }
                        _ => e.into(),
                    })?;
                if created != 1 {
                    return Err(invalid());
                }
                let ws = Workstation::new(id.clone(), owner.user_id, name, credential_hash);
                policy.servers.lock().insert(id.clone(), Arc::new(ws));
                Ok(id)
            })
            .await
    }

    pub async fn revoke(self: &Arc<Self>, account: String, id: String) -> ServerResult<()> {
        let policy = self.clone();
        self.db
            .write(move |db| {
                if db.execute(
                    "DELETE FROM gateway_servers WHERE id=?1 AND account=?2",
                    params![id, account],
                )? != 1
                {
                    return Err(ServerError::not_found("Server not found."));
                }
                if let Some(ws) = policy.servers.lock().remove(&id) {
                    ws.revoked.cancel();
                    if let Status::Connected(link) = &ws.state.lock().status {
                        link.closed.cancel();
                    }
                }
                Ok(())
            })
            .await
    }

    pub fn admits(&self, release: &Version) -> bool {
        self.minimum.as_ref().is_none_or(|m| !release.cmp_precedence(m).is_lt())
    }
}

impl Workstation {
    fn new(id: String, account: String, name: String, credential_hash: String) -> Self {
        Self {
            id,
            account,
            name,
            credential_hash,
            state: Mutex::new(ServerState {
                status: Status::Offline,
                revision: Uuid::new_v4(),
                terminal: false,
                acknowledged: false,
            }),
            last_browser: Mutex::new(None),
            revoked: CancellationToken::new(),
        }
    }

    pub fn observe_browser(&self, version: Option<&Version>, admitted: bool) {
        let mut last = self.last_browser.lock();
        if last.as_ref() != version {
            tracing::info!(workstation = %self.id, ?version, admitted,
                gateway_version = outpost_protocol::WORKSPACE_VERSION, "Gateway browser version");
            *last = version.cloned();
        }
    }

    pub fn attach(&self, link: Arc<Link>) -> bool {
        let mut state = self.state.lock();
        if self.revoked.is_cancelled() {
            return false;
        }
        if let Status::Connected(old) = &state.status {
            old.closed.cancel();
        }
        // On restart only the paired server knows its saved terminal grant.
        // An offline review of read access must never authorize that upgrade.
        if state.terminal != link.terminal {
            state.terminal = link.terminal;
            state.revision = Uuid::new_v4();
            state.acknowledged = false;
        }
        state.status = Status::Connected(link);
        true
    }

    pub fn detach(&self, link: &Arc<Link>) {
        let mut state = self.state.lock();
        link.closed.cancel();
        if matches!(&state.status, Status::Connected(active) if Arc::ptr_eq(active, link)) {
            state.status = Status::Offline;
        }
    }
}

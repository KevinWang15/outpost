//! The Gateway authenticates people. Paired personal servers dial out and
//! expose workspace reads and explicitly granted terminal access.
mod admin;
mod audit;
pub use audit::read_audit;
mod pairing;
pub(crate) use pairing::pairing_routes;
mod policy;
mod read;
mod terminal;
mod tls;
mod transport;

#[cfg(test)]
mod tests;

use self::{
    audit::{Audit, AuditConfig, Event},
    policy::{
        Link, Policy, REVISION_HEADER, SERVER_HEADER, Status, VERSION_HEADER, single, version,
    },
    read::Read,
    transport::{Destination, Listener},
};
use crate::{
    app::WebState,
    auth::{Deployment, Owner, hash_password},
    db::{ServerDb, random_token_b64url},
    loopback::TrustProxy,
    rate_limit::TransferLimiter,
    routes::auth::{account_routes, normalize_email},
    routes::{public_router, reads},
    signed::{now_iso, now_ms},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Path as Param, Request, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{any, delete, post},
};
use outpost_protocol::target::DeploymentMode;
use semver::Version;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, time::timeout};
use tokio_util::sync::CancellationToken;

const ACKNOWLEDGE_PATH: &str = "/api/gateway/servers/{id}/acknowledge";

#[derive(Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Config {
    tunnel_listen: SocketAddr,
    #[serde(skip_serializing_if = "Option::is_none")]
    admin_listen: Option<SocketAddr>,
    tls: tls::ServerTls,
    #[serde(default)]
    signup_open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_pin: Option<String>,
    minimum_version: String,
    audit: AuditConfig,
}

impl Config {
    fn read(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let file = path.canonicalize()?;
            let parent = file.parent().context("missing Gateway configuration directory")?;
            ensure!(
                (file.metadata()?.mode() | parent.metadata()?.mode()) & 0o022 == 0,
                "Gateway configuration and its directory must not be writable by group or others"
            );
        }
        let data = std::fs::read(path).context("reading Gateway configuration")?;
        serde_json::from_slice(&data).context("invalid Gateway configuration")
    }

    fn check_web_root(&self, root: &Path, config: &Path, data: &Path) -> Result<()> {
        // The shared SPA fallback serves files from the client directory
        // before login. Resolve aliases on both sides of this boundary.
        let root = root.canonicalize().context("opening Gateway client directory")?;
        let private = |path: &Path| -> Result<()> {
            ensure!(
                !path.canonicalize()?.starts_with(&root),
                "Gateway configuration, key, account data and audit journal must be outside the client directory"
            );
            Ok(())
        };
        private(config)?;
        private(&self.tls.private_key)?;
        private(data)?;
        if let Some(journal) = self.audit.journal()
            && (matches!(self.audit, AuditConfig::Required(_)) || journal.database.exists())
        {
            private(&journal.database)?;
        }
        Ok(())
    }
}

/// Local administrative command. The operator verifies ownership of the email
/// before delivering this password. Reissuing only replaces an unused invitation.
pub async fn create_user(directory: &Path, email: &str) -> Result<String> {
    let email = normalize_email(email)?;
    let db = ServerDb::open(directory)?;
    let password = random_token_b64url();
    let hash = hash_password(&password).await?;
    let expires = now_ms() + 24 * 60 * 60_000;
    let changed = db
        .write(move |c| {
            let name =
                email.split('@').next().unwrap_or_default().chars().take(80).collect::<String>();
            Ok(c.execute(
                "INSERT INTO users (id,email,name,password_hash,verified_at,created_at)
            VALUES (?1,?2,?3,?4,?5,?5)
            ON CONFLICT(email) DO UPDATE SET password_hash=excluded.password_hash
            WHERE users.password_hash GLOB 'temporary$*'",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    email,
                    name,
                    format!("temporary${expires}${hash}"),
                    now_iso()
                ],
            )?)
        })
        .await?;
    ensure!(changed == 1, "account already active");
    Ok(password)
}

pub struct Gateway {
    router: Router,
    tunnels: Listener,
    admin: Option<admin::Console>,
    shutdown: CancellationToken,
}

/// Extra fields for the regular account session endpoint.
#[derive(Clone)]
pub(crate) struct GatewayAccounts {
    pub signup_open: bool,
    pub recovery: bool,
    policy: Arc<Policy>,
}

impl GatewayAccounts {
    pub fn info(&self, account: Option<&str>) -> serde_json::Value {
        json!({
            "signupOpen": self.signup_open,
            "recovery": self.recovery,
            "notice": account.and(self.policy.notice.as_ref()),
            "servers": account.map(|id| self.policy.servers(id)).unwrap_or_default(),
        })
    }
}

struct Service {
    web: WebState,
    destination: Destination,
    policy: Arc<Policy>,
    audit: Audit,
    reads: TransferLimiter,
    terminals: TransferLimiter,
    shutdown: CancellationToken,
}

impl Gateway {
    pub async fn open(
        path: &Path,
        directory: PathBuf,
        origin: &str,
        env: &HashMap<String, String>,
        trust_proxy: TrustProxy,
        client_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let config = Config::read(path)?;
        let admin = admin::bind(config.admin_listen, path).await?;
        if let Some(root) = &client_dir {
            // Check the resolved location before creating any account data.
            std::fs::create_dir_all(&directory)?;
            config.check_web_root(root, path, &directory)?;
        }
        let deployment = Arc::new(
            Deployment::open_web(directory, origin, None, None, env, config.signup_open).await?,
        );
        let tcp = TcpListener::bind(config.tunnel_listen).await?;
        Self::build(config, deployment, trust_proxy, client_dir, tcp, admin)
    }

    fn build(
        config: Config,
        deployment: Arc<Deployment>,
        trust_proxy: TrustProxy,
        client_dir: Option<PathBuf>,
        tcp: TcpListener,
        admin: Option<admin::Binding>,
    ) -> Result<Self> {
        ensure!(
            deployment.mode() == DeploymentMode::Hosted,
            "Gateway requires hosted authentication"
        );
        ensure!(
            deployment.is_production() || config.tunnel_listen.ip().is_loopback(),
            "a non-loopback tunnel listener requires production HTTPS"
        );
        let hosted = deployment.hosted().context("missing Gateway account configuration")?;
        let recovery = hosted.mailer.is_some() || (config.signup_open && !hosted.production);
        let (tls, expires, pin) = config.tls.acceptor()?;
        let port = tcp.local_addr()?.port();
        let host = hosted.public_url.host_str().context("missing Gateway host")?;
        let address = if port == 443 { host.to_owned() } else { format!("{host}:{port}") };
        let mut pins = vec![pin];
        if let Some(next) = config.next_pin.clone() {
            ensure!(outpost_protocol::validate::is_base64url_43(&next), "invalid nextPin");
            pins.push(next);
        }
        let audit = Audit::open(config.audit.clone())?;
        let policy = Arc::new(Policy::open(
            &config.minimum_version,
            deployment.db.clone(),
            audit.notice.clone(),
        )?);
        let tunnels = Listener { tcp, tls, expires, policy: policy.clone() };
        let shutdown = CancellationToken::new();
        let admin = admin
            .map(|binding| {
                binding.console(&config, &deployment, audit.failed.clone(), shutdown.clone())
            })
            .transpose()?;
        let web = WebState::new(deployment, trust_proxy, client_dir, shutdown.clone());
        let service = Arc::new(Service {
            web: web.clone(),
            destination: Destination { address, pins },
            policy: policy.clone(),
            audit,
            shutdown: shutdown.clone(),
            terminals: TransferLimiter::new(4, 32, "Too many open remote terminals."),
            reads: TransferLimiter::new(4, 32, "Too many concurrent workspace requests."),
        });
        let accounts = GatewayAccounts { signup_open: config.signup_open, recovery, policy };
        let workspace = reads::ROUTES
            .iter()
            .fold(Router::new(), |router, route| router.route(route.path, any(workspace_read)));
        let router = workspace
            .route(terminal::PATH, axum::routing::get(terminal::upgrade))
            .route("/api/gateway/token", post(token))
            .route("/api/gateway/servers/{id}", delete(remove))
            .route(ACKNOWLEDGE_PATH, post(acknowledge))
            .with_state(service)
            .merge(account_routes(Some(accounts)));
        Ok(Self { router: public_router(web, router), tunnels, admin, shutdown })
    }

    pub async fn serve(self, http: TcpListener, stop: impl Future<Output = ()>) -> Result<()> {
        // All listeners and every outstanding workspace request share one lifetime.
        let _cancel = self.shutdown.clone().drop_guard();
        let until = self.shutdown.clone().cancelled_owned();
        tokio::select! {
            result = admin::serve(self.admin, self.shutdown.clone()) => result,
            result = self.tunnels.run(self.shutdown) => result,
            result = crate::serve_with_nodelay(http, self.router, until) => Ok(result?),
            _ = stop => Ok(()),
        }
    }
}

impl FromRequestParts<Arc<Service>> for Owner {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, s: &Arc<Service>) -> Result<Self, Response> {
        s.web
            .deployment
            .owner_from_headers(&parts.headers)
            .await
            .map_err(|e| e.into_response_for_mode(DeploymentMode::Hosted))
    }
}

async fn token(State(s): State<Arc<Service>>, owner: Owner, headers: HeaderMap) -> Response {
    let web = single(&headers, VERSION_HEADER).and_then(version);
    if !web.as_ref().is_some_and(|v| s.policy.admits(v)) {
        return upgrade("web", web.as_ref(), s.policy.minimum.as_ref());
    }
    let Some(email) = s.web.deployment.account(&owner.user_id).and_then(|a| a.account.email) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in again.");
    };
    s.web.respond(
        s.policy
            .invite(owner, email)
            .map(|token| Json(json!({"token":s.destination.code(&token)}))),
    )
}

async fn remove(State(s): State<Arc<Service>>, Param(id): Param<String>, owner: Owner) -> Response {
    s.web.respond(s.policy.revoke(owner.user_id, id).await.map(|()| StatusCode::NO_CONTENT))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Acknowledgement {
    revision: String,
    #[serde(default)]
    terminal: bool,
}

async fn acknowledge(
    State(s): State<Arc<Service>>,
    Param(id): Param<String>,
    owner: Owner,
    Json(ack): Json<Acknowledgement>,
) -> Response {
    let Some(ws) = s.policy.owned(&owner.user_id, &id) else {
        return unbound();
    };
    let stale = || error(StatusCode::CONFLICT, "Gateway policy changed. Review access again.");
    let revision = {
        let state = ws.state.lock();
        if state.revision.to_string() != ack.revision || state.terminal != ack.terminal {
            return stale();
        }
        state.revision
    };
    if let Some(notice) = &s.audit.notice {
        let _permit = match s.reads.acquire(&owner.user_id) {
            Ok(p) => p,
            Err(e) => return e.into_response_for_mode(DeploymentMode::Hosted),
        };
        let event = Event::acknowledgement(owner, id, revision, notice);
        if let Some(rejection) = s.barrier(None, &event).await {
            return rejection;
        }
    }
    let mut state = ws.state.lock();
    if state.revision != revision {
        return stale();
    }
    state.acknowledged = true;
    StatusCode::NO_CONTENT.into_response()
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"message":message}))).into_response()
}

fn unbound() -> Response {
    error(StatusCode::FORBIDDEN, "Select a server paired with this account.")
}

fn offline() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "Server offline. Retry when connected.")
}

fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Gateway auditing unavailable. Contact your administrator.",
    )
}

fn upgrade(component: &str, observed: Option<&Version>, minimum: Option<&Version>) -> Response {
    let message = if component == "workstation" {
        "Update the selected Outpost server."
    } else {
        "Reload the page to update Outpost. If this persists, contact your administrator."
    };
    (StatusCode::UPGRADE_REQUIRED, Json(json!({
        "code":"upgrade_required", "component":component, "message":message,
        "observed":observed.map(ToString::to_string), "minimum":minimum.map(ToString::to_string),
    }))).into_response()
}

async fn workspace_read(State(s): State<Arc<Service>>, owner: Owner, req: Request) -> Response {
    let (id, revision, link) = match s.admit(
        &owner,
        single(req.headers(), SERVER_HEADER),
        single(req.headers(), VERSION_HEADER),
        single(req.headers(), REVISION_HEADER),
    ) {
        Ok(access) => access,
        Err(e) => return e,
    };
    let _permit = match s.reads.acquire(&owner.user_id) {
        Ok(p) => p,
        Err(e) => return e.into_response_for_mode(DeploymentMode::Hosted),
    };
    let read = match timeout(Duration::from_secs(10), Read::parse(req)).await {
        Ok(Ok(read)) => read,
        Ok(Err(status)) => return error(status, "Unsupported workspace request."),
        Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "Request timed out."),
    };
    let mut event = Event::request(owner, id, revision, read.route.path, read.request.body().len());
    // Both directions cross the same commit barrier. A pending commit or
    // dropped request gives no permission to dispatch or release a response.
    let forward = async {
        if let Some(rejection) = s.barrier(Some(&link), &event).await {
            return rejection;
        }
        let reply =
            timeout(Duration::from_secs(45), read.send(&link, &event.owner.login_id, event.id))
                .await;
        let response = match reply {
            Ok(Ok(r)) => {
                event.bytes = r.bytes.len();
                event.results = r.results;
                (r.status, [(header::CONTENT_TYPE, "application/json")], r.bytes).into_response()
            }
            Ok(Err(_)) => {
                event.bytes = 0;
                error(
                    StatusCode::BAD_GATEWAY,
                    "The selected server could not complete this request.",
                )
            }
            Err(_) => {
                event.bytes = 0;
                error(StatusCode::GATEWAY_TIMEOUT, "The selected server did not respond in time.")
            }
        };
        event.status = Some(response.status().as_u16());
        s.barrier(Some(&link), &event).await.unwrap_or(response)
    };
    tokio::select! {
        biased;
        _ = s.audit.failed.cancelled() => unavailable(),
        _ = link.closed.cancelled() => offline(),
        response = forward => response,
    }
}

impl Service {
    // Both HTTP and the first WebSocket message must present the active
    // policy revision and browser version for this exact account and server.
    #[allow(clippy::result_large_err)]
    fn admit(
        &self,
        owner: &Owner,
        id: Option<&str>,
        release: Option<&str>,
        revision: Option<&str>,
    ) -> Result<(String, uuid::Uuid, Arc<Link>), Response> {
        let Some(id) = id else {
            return Err(unbound());
        };
        let Some(ws) = self.policy.owned(&owner.user_id, id) else {
            return Err(unbound());
        };
        let web = release.and_then(version);
        let minimum = self.policy.minimum.as_ref();
        let admitted = web.as_ref().is_some_and(|v| self.policy.admits(v));
        ws.observe_browser(web.as_ref(), admitted);
        if !admitted {
            return Err(upgrade("web", web.as_ref(), minimum));
        }
        // Another tab may have acknowledged a newer notice. A stale tab must
        // refresh its own view of the policy before sending any more reads.
        let state = ws.state.lock();
        if revision != Some(state.revision.to_string().as_str()) {
            return Err(error(
                StatusCode::PRECONDITION_FAILED,
                "Gateway policy changed. Reload and review it again.",
            ));
        }
        if !state.acknowledged {
            return Err(error(
                StatusCode::FORBIDDEN,
                "Review the Gateway notice before connecting.",
            ));
        }
        let link = match &state.status {
            Status::Offline => return Err(offline()),
            Status::Outdated(v) => return Err(upgrade("workstation", Some(v), minimum)),
            Status::Connected(link) => link.clone(),
        };
        Ok((ws.id.clone(), state.revision, link))
    }

    // Recheck both authorities after the durable write. The workstation can
    // disconnect or the user can sign out while the storage call is pending.
    async fn barrier(&self, link: Option<&Link>, event: &Event) -> Option<Response> {
        if self.audit.commit(event).await.is_err() || self.audit.failed.is_cancelled() {
            return Some(unavailable());
        }
        if link.is_some_and(|l| l.closed.is_cancelled()) {
            return Some(offline());
        }
        if !self.web.deployment.active_web_owner(&event.owner) {
            return Some(error(StatusCode::UNAUTHORIZED, "Sign in to continue."));
        }
        None
    }
}

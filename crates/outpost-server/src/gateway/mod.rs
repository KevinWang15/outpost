//! The Gateway authenticates people. Paired personal servers dial out and
//! serve the same workspace router as direct connections.
mod admin;
mod audit;
pub use audit::read_audit;
mod pairing;
pub(crate) use pairing::pairing_routes;
mod policy;
mod proxy;
mod socket;
mod tls;
mod transport;

#[cfg(test)]
mod tests;

use self::{
    audit::{Audit, AuditConfig, Event},
    policy::{Link, Policy, Status, VERSION_HEADER, single, version},
    transport::{Destination, Listener},
};
use crate::{
    app::WebState,
    auth::{DESKTOP_OWNER_PREFIX, Deployment, Owner, hash_password},
    db::{ServerDb, random_token_b64url},
    loopback::TrustProxy,
    rate_limit::{TransferLimiter, TransferPermit},
    routes::auth::{account_routes, normalize_email},
    routes::{CHAT, TERMINAL, public_router, workspace_routes},
    signed::{now_iso, now_ms},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Path as Param, State},
    http::{HeaderMap, StatusCode, request::Parts},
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
};
use tokio::net::TcpListener;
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
    requests: TransferLimiter,
    sockets: TransferLimiter,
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
            sockets: TransferLimiter::new(12, 128, "Too many open remote connections."),
            requests: TransferLimiter::new(24, 256, "Too many concurrent server requests."),
        });
        let accounts = GatewayAccounts { signup_open: config.signup_open, recovery, policy };
        let workspace = workspace_routes().fold(Router::new(), |router, (path, _)| match path {
            TERMINAL | CHAT => router.route(path, axum::routing::get(socket::upgrade)),
            _ => router.route(path, any(proxy::forward)),
        });
        let router = workspace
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
        // App credentials terminate here. Browser cookies and Chat's own
        // bearer grants never authenticate a native workspace request.
        let path = parts.uri.path();
        if path.starts_with("/api/desktop/")
            || (path == TERMINAL && parts.headers.contains_key("authorization"))
            || crate::routes::app_operation(parts)
        {
            return s
                .web
                .desktop
                .authorize(&parts.headers)
                .map_err(|e| e.into_response_for_mode(DeploymentMode::Hosted));
        }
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
        return upgrade("web", web.as_ref(), s.policy.minimum.as_ref()).into_response();
    }
    let Some(email) = s.web.deployment.account(&owner.user_id).and_then(|a| a.account.email) else {
        return reject(StatusCode::UNAUTHORIZED, "Sign in again.").into_response();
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
}

async fn acknowledge(
    State(s): State<Arc<Service>>,
    Param(id): Param<String>,
    owner: Owner,
    Json(ack): Json<Acknowledgement>,
) -> Result<StatusCode, Rejection> {
    let ws = s.policy.owned(&owner.user_id, &id).ok_or_else(unbound)?;
    if ack.revision != ws.revision.to_string() {
        return Err(reject(StatusCode::CONFLICT, "Gateway policy changed. Review access again."));
    }
    if let Some(notice) = &s.audit.notice {
        let _permit = s.request_permit(&owner)?;
        let event = Event::acknowledgement(owner, &ws, notice);
        s.barrier(None, &event).await?;
    }
    let mut state = ws.state.lock();
    if matches!(state.status, Status::Revoked) {
        return Err(unbound());
    }
    state.acknowledged = true;
    Ok(StatusCode::NO_CONTENT)
}

type Rejection = (StatusCode, Json<serde_json::Value>);

fn reject(status: StatusCode, message: &str) -> Rejection {
    (status, Json(json!({"message":message})))
}

fn unbound() -> Rejection {
    reject(StatusCode::FORBIDDEN, "Select a server paired with this account.")
}

fn offline() -> Rejection {
    reject(StatusCode::SERVICE_UNAVAILABLE, "Server offline. Retry when connected.")
}

fn unavailable() -> Rejection {
    reject(
        StatusCode::SERVICE_UNAVAILABLE,
        "Gateway auditing unavailable. Contact your administrator.",
    )
}

fn upgrade(component: &str, observed: Option<&Version>, minimum: Option<&Version>) -> Rejection {
    let message = if component == "app" {
        "Update the Outpost app to connect."
    } else if component == "workstation" {
        "Update the selected Outpost server."
    } else {
        "Reload the page to update Outpost. If this persists, contact your administrator."
    };
    (
        StatusCode::UPGRADE_REQUIRED,
        Json(json!({
            "code":"upgrade_required", "component":component, "message":message,
            "observed":observed.map(ToString::to_string), "minimum":minimum.map(ToString::to_string),
        })),
    )
}

impl Service {
    // HTTP and WebSocket handshakes must present the active
    // policy revision and client version for this exact account and server.
    fn admit(
        &self,
        owner: &Owner,
        id: Option<&str>,
        release: Option<&str>,
        revision: Option<&str>,
    ) -> Result<(String, uuid::Uuid, Arc<Link>), Rejection> {
        let ws = id.and_then(|id| self.policy.owned(&owner.user_id, id)).ok_or_else(unbound)?;
        let client = release.and_then(version);
        let minimum = self.policy.minimum.as_ref();
        let admitted = client.as_ref().is_some_and(|v| self.policy.admits(v));
        let mut state = ws.state.lock();
        let kind = if owner.login_id.starts_with(DESKTOP_OWNER_PREFIX) {
            "app"
        } else {
            "web"
        };
        state.observe_client(&ws.id, kind, client.as_ref(), admitted);
        if !admitted {
            return Err(upgrade(kind, client.as_ref(), minimum));
        }
        // Another tab may have acknowledged a newer notice. A stale tab must
        // refresh its own view of the policy before sending any more operations.
        if revision != Some(ws.revision.to_string().as_str()) {
            return Err(reject(
                StatusCode::PRECONDITION_FAILED,
                "Gateway policy changed. Reload and review it again.",
            ));
        }
        if !state.acknowledged {
            return Err(reject(
                StatusCode::FORBIDDEN,
                "Review the Gateway notice before connecting.",
            ));
        }
        let link = match &state.status {
            Status::Revoked => return Err(unbound()),
            Status::Offline => return Err(offline()),
            Status::Outdated(v) => return Err(upgrade("workstation", Some(v), minimum)),
            Status::Connected(link) => link.clone(),
        };
        Ok((ws.id.clone(), ws.revision, link))
    }

    // Recheck both authorities after the durable write. The workstation can
    // disconnect or the user can sign out while the storage call is pending.
    async fn barrier(&self, link: Option<&Link>, event: &Event) -> Result<(), Rejection> {
        self.audit.commit(event).await.map_err(|_| unavailable())?;
        self.check_access(link, &event.owner)
    }

    fn request_permit(&self, owner: &Owner) -> Result<TransferPermit, Rejection> {
        self.requests.acquire(&owner.user_id).map_err(|e| reject(e.status, &e.message))
    }

    fn check_access(&self, link: Option<&Link>, owner: &Owner) -> Result<(), Rejection> {
        if self.audit.failed.is_cancelled() {
            return Err(unavailable());
        }
        if self.shutdown.is_cancelled() || link.is_some_and(|l| l.closed.is_cancelled()) {
            return Err(offline());
        }
        if !self.web.desktop.active(owner) {
            return Err(reject(StatusCode::UNAUTHORIZED, "Sign in to continue."));
        }
        Ok(())
    }
}

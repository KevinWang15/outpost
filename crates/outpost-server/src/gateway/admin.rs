//! Host-only Gateway administration. This listener has its own assets,
//! authentication and routing. It never uses employee cookies or proxy trust.
use super::{
    Config,
    audit::{self, AuditConfig, JournalConfig},
    policy::{Policy, single},
};
use crate::{
    PeerAddr,
    auth::Deployment,
    db::{ServerDb, random_token_b64url, sha256_hex},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Query, Request, State},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Write,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
};
use subtle::ConstantTimeEq;
use tempfile::NamedTempFile;
use tokio::{net::TcpListener, task::spawn_blocking};
use tokio_util::sync::CancellationToken;

pub(super) struct Binding {
    listener: TcpListener,
    config_path: PathBuf,
}

pub(super) async fn bind(address: Option<SocketAddr>, path: &Path) -> Result<Option<Binding>> {
    let Some(addr) = address else { return Ok(None) };
    ensure!(addr.ip() == Ipv4Addr::LOCALHOST, "adminListen must use 127.0.0.1");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, addr.port()))
        .await
        .context("binding Gateway admin listener")?;
    Ok(Some(Binding { listener, config_path: path.to_owned() }))
}

pub(super) struct Console {
    pub listener: TcpListener,
    router: Router,
    token_file: NamedTempFile,
}

struct Admin {
    host: String,
    origin: String,
    bearer: String,
    running: Config,
    config_path: PathBuf,
    directory: PathBuf,
    accounts: ServerDb,
    signup_allowed: bool,
    audit_failed: CancellationToken,
    shutdown: CancellationToken,
    writes: Mutex<()>,
}

impl Binding {
    pub fn console(
        self,
        config: &Config,
        deployment: &Deployment,
        audit_failed: CancellationToken,
        shutdown: CancellationToken,
    ) -> Result<Console> {
        let port = self.listener.local_addr()?.port();
        let host = if port == 80 { "127.0.0.1".into() } else { format!("127.0.0.1:{port}") };
        let token = random_token_b64url();
        let mut token_file = tempfile::Builder::new()
            .prefix("admin-")
            .suffix(".token")
            .tempfile_in(&deployment.directory)?;
        writeln!(token_file, "{token}")?;
        let state = Arc::new(Admin {
            origin: format!("http://{host}"),
            host,
            bearer: format!("Bearer {token}"),
            running: config.clone(),
            config_path: self.config_path,
            directory: deployment.directory.canonicalize()?,
            accounts: deployment.db.clone(),
            signup_allowed: !deployment.is_production()
                || deployment.hosted().is_some_and(|h| h.mailer.is_some()),
            audit_failed,
            shutdown,
            writes: Mutex::new(()),
        });
        let router = Router::new()
            .route(
                "/",
                get(async || Html(include_str!("../../../../frontend/gateway-admin/index.html"))),
            )
            .route(
                "/admin.css",
                get(async || {
                    (
                        [(header::CONTENT_TYPE, "text/css")],
                        include_str!("../../../../frontend/gateway-admin/admin.css"),
                    )
                }),
            )
            .route(
                "/admin.js",
                get(async || {
                    (
                        [(header::CONTENT_TYPE, "text/javascript")],
                        include_str!("../../../../frontend/gateway-admin/admin.js"),
                    )
                }),
            )
            .route(
                "/outpost.svg",
                get(async || {
                    (
                        [(header::CONTENT_TYPE, "image/svg+xml")],
                        include_str!("../../../../public/outpost.svg"),
                    )
                }),
            )
            .merge(review_assets())
            .route("/api/settings", get(settings).put(save))
            .route("/api/audit", get(events))
            .route("/api/audit/{id}", get(recording))
            .layer(DefaultBodyLimit::max(32 * 1024))
            .layer(middleware::from_fn_with_state(state.clone(), guard))
            .with_state(state);
        Ok(Console { listener: self.listener, router, token_file })
    }
}

pub(super) async fn serve(console: Option<Console>, shutdown: CancellationToken) -> Result<()> {
    let Some(console) = console else { return std::future::pending().await };
    println!("Gateway admin listening at http://{}", console.listener.local_addr()?);
    println!("Gateway admin token file: {}", console.token_file.path().display());
    crate::serve_with_nodelay(console.listener, console.router, shutdown.cancelled_owned()).await?;
    Ok(())
}

async fn guard(
    State(admin): State<Arc<Admin>>,
    ConnectInfo(PeerAddr(peer)): ConnectInfo<PeerAddr>,
    req: Request,
    next: Next,
) -> Response {
    let headers = req.headers();
    let origin = single(headers, "origin");
    let valid_origin = if headers.contains_key(header::ORIGIN) {
        origin == Some(admin.origin.as_str())
    } else {
        matches!(*req.method(), Method::GET | Method::HEAD)
    };
    let valid_site = !headers.contains_key("sec-fetch-site")
        || matches!(single(headers, "sec-fetch-site"), Some("same-origin" | "none"));
    let forwarded = headers.keys().any(|k| {
        matches!(k.as_str(), "forwarded" | "x-real-ip") || k.as_str().starts_with("x-forwarded-")
    });
    let mut response = if admin.shutdown.is_cancelled()
        || peer.ip() != Ipv4Addr::LOCALHOST
        || single(headers, "host") != Some(&admin.host)
        || !valid_origin
        || !valid_site
        || forwarded
        || req.uri().authority().is_some()
    {
        StatusCode::FORBIDDEN.into_response()
    } else if !matches!(
        req.uri().path(),
        "/" | "/admin.css" | "/admin.js" | "/outpost.svg" | "/review.css" | "/review.js"
    ) && !single(headers, "authorization")
        .is_some_and(|value| bool::from(value.as_bytes().ct_eq(admin.bearer.as_bytes())))
    {
        StatusCode::UNAUTHORIZED.into_response()
    } else {
        next.run(req).await
    };
    for (name, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
        ),
    ] {
        response.headers_mut().insert(name, value.parse().unwrap());
    }
    response
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Settings {
    audit_required: bool,
    notice: String,
    minimum_version: String,
    signup_open: bool,
}

impl From<&Config> for Settings {
    fn from(config: &Config) -> Self {
        Self {
            audit_required: matches!(config.audit, AuditConfig::Required(_)),
            notice: config.audit.journal().map(|j| j.notice.clone()).unwrap_or_default(),
            minimum_version: config.minimum_version.clone(),
            signup_open: config.signup_open,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    revision: String,
    settings: Settings,
}

type Failure = (StatusCode, &'static str);
const UNAVAILABLE: Failure = (
    StatusCode::SERVICE_UNAVAILABLE,
    "The Gateway configuration is unavailable. Check the file and its permissions.",
);
const CONFLICT: Failure =
    (StatusCode::CONFLICT, "The configuration changed. Reload settings before saving.");
const NO_JOURNAL: Failure = (
    StatusCode::SERVICE_UNAVAILABLE,
    "The audit journal is unavailable. Check its location and permissions.",
);

fn revision(config: &Config) -> Result<String, Failure> {
    Ok(sha256_hex(&serde_json::to_vec(config).map_err(|_| UNAVAILABLE)?))
}

impl Admin {
    fn view(&self, saved: &Config) -> Result<Json<Value>, Failure> {
        Ok(Json(json!({
            "running": Settings::from(&self.running),
            "saved": Settings::from(saved),
            "revision": revision(saved)?,
            "restartRequired": *saved != self.running,
            "auditFailed": self.audit_failed.is_cancelled(),
            "hasJournal": saved.audit.journal().is_some(),
            "signupAllowed": self.signup_allowed,
            "version": outpost_protocol::WORKSPACE_VERSION,
        })))
    }

    fn update(&self, update: Update) -> Result<Json<Value>, Failure> {
        let _lock = self.writes.lock();
        let mut config = Config::read(&self.config_path).map_err(|_| UNAVAILABLE)?;
        if update.revision != revision(&config)? {
            return Err(CONFLICT);
        }
        let settings = update.settings;
        Policy::minimum(&settings.minimum_version)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Enter a release such as 1.0.12 or none."))?;
        if settings.signup_open && !self.signup_allowed {
            return Err((
                StatusCode::BAD_REQUEST,
                "Configure email delivery before opening signup.",
            ));
        }
        if settings.audit_required && settings.notice.trim().is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "Enter the audit reviewers and retention period in the notice.",
            ));
        }
        let journal = config.audit.journal().cloned();
        config.audit = if settings.audit_required {
            // Only first setup provisions a file. A lost existing volume must
            // never be silently replaced on save, enable or restart.
            let database = match journal {
                Some(journal) => journal.database,
                None => audit::provision(&self.directory).map_err(|_| NO_JOURNAL)?,
            };
            audit::preflight(&database).map_err(|_| NO_JOURNAL)?;
            AuditConfig::Required(JournalConfig { database, notice: settings.notice })
        } else {
            AuditConfig::Off { archive: journal }
        };
        config.signup_open = settings.signup_open;
        config.minimum_version = settings.minimum_version;
        self.persist(&config, &update.revision)?;
        self.view(&config)
    }

    fn persist(&self, config: &Config, previous: &str) -> Result<(), Failure> {
        let path = &self.config_path;
        let metadata = path.symlink_metadata().map_err(|_| UNAVAILABLE)?;
        if !metadata.is_file() || metadata.permissions().readonly() {
            return Err(UNAVAILABLE);
        }
        let parent =
            path.canonicalize().map_err(|_| UNAVAILABLE)?.parent().ok_or(UNAVAILABLE)?.to_owned();
        let mut file = NamedTempFile::new_in(&parent).map_err(|_| UNAVAILABLE)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1
                || metadata.uid() != file.as_file().metadata().map_err(|_| UNAVAILABLE)?.uid()
            {
                return Err(UNAVAILABLE);
            }
        }
        serde_json::to_writer_pretty(&mut file, config).map_err(|_| UNAVAILABLE)?;
        file.write_all(b"\n").and_then(|_| file.as_file().sync_all()).map_err(|_| UNAVAILABLE)?;
        if self.shutdown.is_cancelled()
            || revision(&Config::read(path).map_err(|_| UNAVAILABLE)?)? != previous
        {
            return Err(CONFLICT);
        }
        file.persist(path).map_err(|_| UNAVAILABLE)?;
        #[cfg(unix)]
        std::fs::File::open(parent).and_then(|dir| dir.sync_all()).map_err(|_| UNAVAILABLE)?;
        Ok(())
    }
}

async fn settings(State(admin): State<Arc<Admin>>) -> Result<Json<Value>, Failure> {
    spawn_blocking(move || admin.view(&Config::read(&admin.config_path).map_err(|_| UNAVAILABLE)?))
        .await
        .map_err(|_| UNAVAILABLE)?
}

async fn save(
    State(admin): State<Arc<Admin>>,
    Json(update): Json<Update>,
) -> Result<Json<Value>, Failure> {
    spawn_blocking(move || admin.update(update)).await.map_err(|_| UNAVAILABLE)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    before: Option<i64>,
    #[serde(default)]
    recordings: bool,
}

async fn events(
    State(admin): State<Arc<Admin>>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, Failure> {
    const SIZE: usize = 50;
    let Some(journal) = admin.running.audit.journal() else {
        return Ok(Json(json!({"events":[], "older":false})));
    };
    let path = journal.database.clone();
    let mut rows = spawn_blocking(move || {
        audit::read_page(&path, None, page.before, SIZE + 1, page.recordings)
    })
    .await
    .map_err(|_| NO_JOURNAL)?
    .map_err(|_| NO_JOURNAL)?;
    let older = rows.len() > SIZE;
    rows.truncate(SIZE);
    // Friendly labels are current account data. The journal retains only IDs.
    admin
        .accounts
        .read(move |db| {
            let mut lookup = db.prepare(
                "SELECT u.email, s.name FROM users u LEFT JOIN gateway_servers s
            ON s.account = u.id AND s.id = ?2 WHERE u.id = ?1",
            )?;
            for row in &mut rows {
                if let Some((email, server)) = lookup
                    .query_row([row["accountId"].as_str(), row["serverId"].as_str()], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                    })
                    .optional()?
                {
                    row["accountEmail"] = json!(email);
                    row["serverName"] = json!(server);
                }
            }
            Ok(Json(json!({"events":rows, "older":older})))
        })
        .await
        .map_err(|_| NO_JOURNAL)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    #[serde(default)]
    after: u64,
    #[serde(default)]
    overview: bool,
}

async fn recording(
    State(admin): State<Arc<Admin>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(page): Query<Position>,
) -> Result<Json<Value>, Failure> {
    let missing = (StatusCode::NOT_FOUND, "No terminal recording for this operation.");
    let id = uuid::Uuid::parse_str(&id).map_err(|_| missing)?;
    let path = admin.running.audit.journal().ok_or(missing)?.database.clone();
    spawn_blocking(move || audit::read_recording(&path, id, page.after, page.overview))
        .await
        .map_err(|_| NO_JOURNAL)?
        .map_err(|_| NO_JOURNAL)?
        .map(Json)
        .ok_or(missing)
}

// Never expose the review bundle to the employee-facing asset server.
fn review_assets<S: Clone + Send + Sync + 'static>() -> Router<S> {
    let routes = Router::new();
    #[cfg(audit_assets)]
    let routes = routes
        .route(
            "/review.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../../../../dist/audit/review.js"),
                )
            }),
        )
        .route(
            "/review.css",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../../../../dist/audit/review.css"),
                )
            }),
        );
    routes
}

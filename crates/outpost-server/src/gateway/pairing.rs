//! Pair the workspace that the user opened. The browser supplies neither an
//! owner nor a destination URL. Only a POST body can carry a pairing token.
use super::{
    Rejection, proxy, reject, tls,
    transport::{Connection, ConnectionState, Connector, Destination, Preview, rejection},
};
use crate::{
    app::{AppState, WebState},
    auth::Owner,
    db::ServerDb,
    error::{ServerError, ServerResult},
    rate_limit::RateLimit,
};
use axum::{
    Json, Router,
    extract::{FromRequestParts, State},
    http::{StatusCode, request::Parts},
    response::Response,
    routing::{get, post},
};
use dashmap::DashMap;
use outpost_protocol::validate::is_valid_name;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

struct Pairing {
    app: AppState,
    workspaces: DashMap<String, Arc<Mutex<Slot>>>,
    limits: RateLimit,
    client: tls::Client,
}

#[derive(Default)]
enum Slot {
    #[default]
    Disconnected,
    Pending(Review),
    Active(Active),
}

struct Workspace {
    owner: Owner,
    slot: Arc<Mutex<Slot>>,
}

impl FromRequestParts<Arc<Pairing>> for Workspace {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<Pairing>) -> Result<Self, Response> {
        let owner = state
            .app
            .deployment
            .owner_from_headers(&parts.headers)
            .await
            .map_err(|e| e.into_response_for_mode(state.app.deployment.mode()))?;
        let slot = state.workspaces.entry(owner.user_id.clone()).or_default().clone();
        Ok(Self { owner, slot })
    }
}

struct Review {
    id: String,
    login_id: String,
    destination: Destination,
    token: String,
    preview: Preview,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    workspace: bool,
    revision: String,
    connection: Connection,
}

struct Active {
    address: String,
    name: String,
    email: String,
    state: watch::Receiver<ConnectionState>,
    stop: CancellationToken,
}

fn key(user_id: &str) -> String {
    format!("gateway_connection:{user_id}")
}

async fn forget(db: &ServerDb, key: String) -> ServerResult<()> {
    db.write(move |db| {
        db.execute("DELETE FROM settings WHERE key=?1", [key])?;
        Ok(())
    })
    .await
}

impl Pairing {
    fn start(
        &self,
        user_id: &str,
        binding: Binding,
        slot: Arc<Mutex<Slot>>,
    ) -> anyhow::Result<Active> {
        let Binding { workspace, revision, connection: c } = binding;
        anyhow::ensure!(workspace, "server access was not granted");
        let (tx, state) = watch::channel(ConnectionState::Connecting);
        let stop = self.app.shutdown.child_token();
        let active = Active {
            address: c.destination.address.clone(),
            name: c.name.clone(),
            email: c.email.clone(),
            state,
            stop: stop.clone(),
        };
        // A persistent connection outlives the browser login. As for Desktop
        // access, a hosted password change invalidates its account revision.
        let deployment = self.app.deployment.clone();
        let user = user_id.to_owned();
        let running = stop.clone();
        let current = move || {
            !running.is_cancelled()
                && deployment.account(&user).is_some_and(|a| a.revision == revision)
        };
        anyhow::ensure!(current(), "server account changed");
        let routes = proxy::workstation(&self.app, user_id, &c.id, current.clone());
        let connector = Connector::new(c, self.client.clone(), tx.clone())?;
        let db = self.app.deployment.db.clone();
        let saved = key(user_id);
        tokio::spawn(async move {
            // Expire even idle WebSockets and downloads after a password change.
            let revoked = async {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    if !current() {
                        break;
                    }
                }
            };
            let end = tokio::select! {
                _ = stop.cancelled() => return,
                result = connector.run(routes) => result,
                _ = revoked => {
                    stop.cancel();
                    tx.send_replace(ConnectionState::Revoked);
                    return;
                },
            };
            if end == ConnectionState::Revoked {
                let mut slot = slot.lock().await;
                // Disconnect cancels this connector under the same lock before a new pairing can start.
                if stop.is_cancelled() {
                    return;
                }
                match forget(&db, saved).await {
                    Ok(()) => *slot = Slot::Disconnected,
                    Err(_) => tracing::warn!("Could not erase the revoked Gateway connection."),
                }
            }
            stop.cancel();
            tx.send_replace(end);
        });
        Ok(active)
    }

    fn restore(&self) -> anyhow::Result<()> {
        let saved = self.app.deployment.db.read_sync(|db| {
            let mut query =
                db.prepare("SELECT key,value FROM settings WHERE key GLOB 'gateway_connection:*'")?;
            let rows =
                query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for (key, data) in saved {
            let Some(user_id) = key.strip_prefix("gateway_connection:") else {
                continue;
            };
            let slot = self.workspaces.entry(user_id.to_owned()).or_default().clone();
            let mut guard = slot.try_lock()?;
            let restore = || self.start(user_id, serde_json::from_str(&data)?, slot.clone());
            match restore() {
                Ok(active) => *guard = Slot::Active(active),
                Err(_) => tracing::warn!(
                    "Could not restore a Gateway connection. Pair this server again."
                ),
            }
        }
        Ok(())
    }
}

pub(crate) fn pairing_routes(state: &AppState) -> Router<WebState> {
    router(state, tls::Client::new(state.deployment.is_production()))
}

pub(super) fn router(state: &AppState, client: tls::Client) -> Router<WebState> {
    let pairing = Pairing {
        app: state.clone(),
        workspaces: DashMap::new(),
        limits: RateLimit::new(),
        client,
    };
    if pairing.restore().is_err() {
        tracing::error!("Could not restore Gateway connections. Direct access remains available.");
    }
    Router::new()
        .route("/api/gateway/connection", get(status).post(connect).delete(disconnect))
        .route("/api/gateway/preview", post(preview))
        .with_state(Arc::new(pairing))
}

async fn status(workspace: Workspace) -> Json<serde_json::Value> {
    let slot = workspace.slot.lock().await;
    Json(match &*slot {
        Slot::Active(c) => {
            json!({"address":c.address, "name":c.name, "email":c.email, "state":*c.state.borrow()})
        }
        Slot::Disconnected | Slot::Pending(_) => json!({"state":"disconnected"}),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Token {
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Confirm {
    #[serde(default)]
    workspace: bool,
    review_id: String,
    name: String,
}

fn problem(err: anyhow::Error) -> Rejection {
    if let Some(e) = err.downcast_ref::<ServerError>()
        && e.status.is_client_error()
    {
        return reject(e.status, &e.message);
    }
    let message = match rejection(&err) {
        Some(StatusCode::UPGRADE_REQUIRED) => "Update this Outpost server to join the Gateway.",
        Some(StatusCode::FORBIDDEN) => {
            "This token is invalid or expired. Generate a new one on the Gateway."
        }
        _ => "Could not verify the Gateway. Check the token, network and Gateway address.",
    };
    reject(StatusCode::BAD_REQUEST, message)
}

async fn preview(
    State(pairing): State<Arc<Pairing>>,
    Workspace { owner, slot }: Workspace,
    Json(input): Json<Token>,
) -> Result<Json<serde_json::Value>, Rejection> {
    pairing.limits.consume(&owner.user_id, 20).map_err(|e| reject(e.status, &e.message))?;
    let (destination, token) = Destination::parse(&input.token).map_err(problem)?;
    let mut slot = slot.lock().await;
    if matches!(*slot, Slot::Active(_)) {
        return Err(reject(StatusCode::CONFLICT, "Disconnect the current Gateway first."));
    }
    let preview = destination.preview(&pairing.client, token).await.map_err(problem)?;
    let id = uuid::Uuid::new_v4().to_string();
    let response = Json(json!({
        "address": destination.address, "email": preview.email,
        "notice": preview.notice, "reviewId": id
    }));
    *slot = Slot::Pending(Review {
        id,
        login_id: owner.login_id,
        destination,
        token: token.to_owned(),
        preview,
    });
    Ok(response)
}

async fn connect(
    State(pairing): State<Arc<Pairing>>,
    Workspace { owner, slot }: Workspace,
    Json(input): Json<Confirm>,
) -> Result<StatusCode, Rejection> {
    // Never promote an earlier read or attachment grant to full workspace access.
    if !input.workspace {
        return Err(reject(
            StatusCode::BAD_REQUEST,
            "Pairing grants access to this server with your permissions. Reload the page and review the connection again.",
        ));
    }
    let name = input.name.trim().to_owned();
    if !is_valid_name(&name) {
        return Err(reject(StatusCode::BAD_REQUEST, "Enter a server name of up to 80 characters."));
    }
    let mut guard = slot.lock().await;
    // A stale tab cannot consume another login's review or replace an active connection.
    let review = match std::mem::take(&mut *guard) {
        Slot::Pending(r) if r.id == input.review_id && r.login_id == owner.login_id => r,
        other => {
            *guard = other;
            return Err(reject(
                StatusCode::CONFLICT,
                "This review is no longer current. Paste the token again.",
            ));
        }
    };
    let deployment = &pairing.app.deployment;
    let expired = || reject(StatusCode::UNAUTHORIZED, "Sign in again.");
    let account = deployment.account(&owner.user_id).ok_or_else(expired)?;
    let connection = review
        .destination
        .register(&pairing.client, &review.token, &review.preview, name)
        .await
        .map_err(problem)?;
    if !deployment.active_web_owner(&owner) {
        return Err(expired());
    }
    let binding = Binding { workspace: true, revision: account.revision, connection };
    let failed = || {
        reject(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save this connection. Remove the server on the Gateway and pair again.",
        )
    };
    let data = serde_json::to_string(&binding).map_err(|_| failed())?;
    deployment.db.set_setting(key(&owner.user_id), data).await.map_err(|_| failed())?;
    *guard =
        Slot::Active(pairing.start(&owner.user_id, binding, slot.clone()).map_err(|_| failed())?);
    Ok(StatusCode::NO_CONTENT)
}

async fn disconnect(
    State(pairing): State<Arc<Pairing>>,
    Workspace { owner, slot }: Workspace,
) -> Result<StatusCode, Rejection> {
    let mut slot = slot.lock().await;
    if let Slot::Active(c) = std::mem::take(&mut *slot) {
        c.stop.cancel();
    }
    forget(&pairing.app.deployment.db, key(&owner.user_id)).await.map_err(|_| {
        reject(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not erase the connection. Remove this server on the Gateway before restarting.",
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

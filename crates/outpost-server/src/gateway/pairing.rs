//! Pair the workspace that the user opened. The browser supplies neither an
//! owner nor a destination URL. Only a POST body can carry a pairing token.
use super::{
    proxy, tls,
    transport::{Connection, Connector, Destination, Preview, rejection},
};
use crate::{
    app::{AppState, WebState},
    auth::Owner,
    error::ServerError,
    rate_limit::RateLimit,
};
use axum::{
    Json, Router,
    extract::{FromRequestParts, State},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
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
struct Slot {
    active: Option<Active>,
    pending: Option<Review>,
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
    state: watch::Receiver<&'static str>,
    stop: CancellationToken,
}

fn key(user_id: &str) -> String {
    format!("gateway_connection:{user_id}")
}

impl Pairing {
    fn start(&self, user_id: &str, binding: Binding) -> anyhow::Result<Active> {
        let Binding { workspace, revision, connection: c } = binding;
        anyhow::ensure!(workspace, "workspace access was not granted");
        let (tx, state) = watch::channel("connecting");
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
        anyhow::ensure!(current(), "workspace account changed");
        let routes = proxy::workstation(&self.app, user_id, &c.id, current.clone());
        let connector = Connector::new(c, self.client.clone(), tx.clone())?;
        tokio::spawn(async move {
            // Expire even idle WebSockets and downloads after a password change.
            let revoked = async {
                while current() {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                tx.send_replace("revoked");
                stop.cancel();
            };
            tokio::select! {
                _ = connector.run(routes, stop.clone()) => {},
                _ = revoked => {},
            }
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
            let restore = || self.start(user_id, serde_json::from_str(&data)?);
            match restore() {
                Ok(active) => {
                    let slot = Slot { active: Some(active), pending: None };
                    self.workspaces.insert(user_id.to_owned(), Arc::new(Mutex::new(slot)));
                }
                Err(_) => tracing::warn!(
                    "Could not restore a Gateway connection. Pair this workspace again."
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
    Json(match slot.active.as_ref() {
        Some(c) => {
            json!({"address":c.address, "name":c.name, "email":c.email, "state":*c.state.borrow()})
        }
        None => json!({"state":"disconnected"}),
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

fn problem(err: anyhow::Error) -> Response {
    let message = match rejection(&err) {
        Some(StatusCode::UPGRADE_REQUIRED) => "Update this Outpost server to join the Gateway.",
        Some(StatusCode::FORBIDDEN) => {
            "This token is invalid or expired. Generate a new one on the Gateway."
        }
        _ => "Could not verify the Gateway. Check the token, network and Gateway address.",
    };
    if let Some(e) = err.downcast_ref::<ServerError>() {
        return e.clone().into_response_for_mode(outpost_protocol::target::DeploymentMode::Hosted);
    }
    super::error(StatusCode::BAD_REQUEST, message)
}

async fn preview(
    State(pairing): State<Arc<Pairing>>,
    workspace: Workspace,
    Json(input): Json<Token>,
) -> Response {
    let result = async {
        let owner = workspace.owner;
        pairing.limits.consume(&owner.user_id, 20)?;
        let (destination, token) = Destination::parse(&input.token)?;
        let mut slot = workspace.slot.lock().await;
        if slot.active.is_some() {
            return Err(ServerError::conflict("Disconnect the current Gateway first.").into());
        }
        let info = destination.preview(&pairing.client, token).await?;
        let id = uuid::Uuid::new_v4().to_string();
        let response = Json(json!({"address":destination.address,"email":info.email,
            "notice":info.notice,"reviewId":id}));
        slot.pending = Some(Review {
            id,
            login_id: owner.login_id,
            destination,
            token: token.to_owned(),
            preview: info,
        });
        Ok::<_, anyhow::Error>(response)
    }
    .await;
    match result {
        Ok(body) => body.into_response(),
        Err(e) => problem(e),
    }
}

async fn connect(
    State(pairing): State<Arc<Pairing>>,
    workspace: Workspace,
    Json(input): Json<Confirm>,
) -> Response {
    // Never promote an earlier read or attachment grant to full workspace access.
    if !input.workspace {
        return super::error(
            StatusCode::BAD_REQUEST,
            "Pairing grants full workspace access. Reload the page and review the connection again.",
        );
    }
    let mut slot = workspace.slot.lock().await;
    let owner = workspace.owner;
    if slot.active.is_some() {
        return super::error(StatusCode::CONFLICT, "Disconnect the current Gateway first.");
    }
    let name = input.name.trim().to_owned();
    if !is_valid_name(&name) {
        return super::error(
            StatusCode::BAD_REQUEST,
            "Enter a server name of up to 80 characters.",
        );
    }
    let review = slot.pending.take_if(|r| r.id == input.review_id && r.login_id == owner.login_id);
    let Some(review) = review else {
        return super::error(
            StatusCode::CONFLICT,
            "This review is no longer current. Paste the token again.",
        );
    };
    let result = async {
        let account = pairing
            .app
            .deployment
            .account(&owner.user_id)
            .ok_or_else(|| ServerError::unauthorized("Sign in again."))?;
        let connection = review
            .destination
            .register(&pairing.client, &review.token, &review.preview, name)
            .await?;
        if !pairing.app.deployment.active_web_owner(&owner) {
            return Err(ServerError::unauthorized("Sign in again.").into());
        }
        let binding = Binding { workspace: true, revision: account.revision, connection };
        pairing
            .app
            .deployment
            .db
            .set_setting(key(&owner.user_id), serde_json::to_string(&binding)?)
            .await?;
        slot.active = Some(pairing.start(&owner.user_id, binding)?);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => problem(e),
    }
}

async fn disconnect(State(pairing): State<Arc<Pairing>>, workspace: Workspace) -> Response {
    let mut slot = workspace.slot.lock().await;
    slot.pending.take();
    if let Some(c) = slot.active.take() {
        c.stop.cancel();
    }
    let key = key(&workspace.owner.user_id);
    match pairing
        .app
        .deployment
        .db
        .write(move |db| {
            db.execute("DELETE FROM settings WHERE key=?1", [key])?;
            Ok(())
        })
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => super::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not erase the connection. Remove this server on the Gateway before restarting.",
        ),
    }
}

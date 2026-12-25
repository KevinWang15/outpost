//! Saved server accounts and their authorization lifetime:
//! each login's connection status, the one boundary every credential-bearing request
//! goes through, connecting, signing out and checking logins with their servers.
use super::{
    Accounts, State,
    api::{self, Call},
    auth::{Entry, server_origin},
    logins::SavedLogin,
    now_ms,
    sessions::SessionServer,
};
use crate::service::{
    ServiceError,
    error::Result,
    types::{BoxFuture, DesktopLaunch, SessionRef},
};
use futures_util::{FutureExt, future::Shared};
use outpost_client::workspace::{self, Workspace};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// Work several callers wait for together.
pub(super) type Work<T> = Shared<BoxFuture<Result<T>>>;

/// How a saved login's server last answered (`ServerConnection`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Status {
    Checking,
    Connected,
    Offline,
    Expired,
    SigningOut,
}

/// A server's status, for the login it was found with: a new login starts afresh.
pub(super) struct Connection {
    login: Workspace,
    status: Status,
    error: Option<String>,
}

impl Connection {
    pub(super) fn is_connected(&self, login: &Workspace) -> bool {
        self.status == Status::Connected && self.login.same_route(login)
    }
}

impl Accounts {
    /// The saved accounts as the home view lists them (`ServerAccountSummary`): no
    /// trust data or credentials.
    pub(super) fn summaries(&self, state: &State) -> Vec<Value> {
        let now = now_ms();
        self.logins
            .list()
            .into_iter()
            .map(|login| {
                let connection = state
                    .connections
                    .get(&login.key)
                    .filter(|connection| connection.login.same_route(&login));
                let status = if state.signing_out.contains_key(&login.origin) {
                    Status::SigningOut
                } else if login.credential.expires_at <= now {
                    Status::Expired
                } else {
                    connection.map_or(Status::Offline, |connection| connection.status)
                };
                let status = if login.unavailable().is_some() && status == Status::Connected {
                    Status::Offline
                } else {
                    status
                };
                let error = match status {
                    Status::Offline if login.unavailable().is_some() => login.unavailable().map(str::to_owned),
                    Status::Expired => Some("Sign-in expired. Connect this server again.".to_owned()),
                    _ => connection.and_then(|connection| connection.error.clone()),
                };
                json!({
                    "origin": login.key,
                    "loginOrigin": login.origin,
                    "serverName": login.server.as_ref().map(|s| &s.name),
                    "gateway": login.credential.gateway.is_some(),
                    "review": login.server.as_ref().is_some_and(|s| !s.acknowledged),
                    "account": login.credential.account,
                    "canCreate": self.is_valid(state, &login),
                    "expiresAt": login.credential.expires_at,
                    "status": status,
                    "error": error,
                })
            })
            .collect()
    }

    /// Whether the login is still the server's, and the app is not quitting or
    /// signing out of it.
    fn is_current(&self, state: &State, login: &Workspace) -> bool {
        !self.lifetime.is_cancelled()
            && !state.signing_out.contains_key(&login.origin)
            && self
                .logins
                .get(&login.key)
                .is_some_and(|live| live.same_route(login))
    }

    /// Current, unexpired and not refused by its server.
    fn is_valid(&self, state: &State, login: &Workspace) -> bool {
        let refused = state.connections.get(&login.key).is_some_and(|connection| {
            connection.login.same_route(login) && connection.status == Status::Expired
        });
        login.unavailable().is_none()
            && self.is_current(state, login)
            && login.credential.expires_at > now_ms()
            && !refused
    }

    pub(super) fn current(&self, login: &Workspace) -> bool {
        self.is_current(&self.state(), login)
    }

    pub(super) fn valid(&self, login: &Workspace) -> bool {
        self.is_valid(&self.state(), login)
    }

    /// Record how the login's server answered, announcing a change. Once a server
    /// refuses a login, no later answer to an earlier request revives it.
    pub(super) fn connection(&self, login: &Workspace, status: Status, error: Option<String>) {
        {
            let mut state = self.state();
            if !self.is_current(&state, login) {
                return;
            }
            if let Some(previous) = state
                .connections
                .get(&login.key)
                .filter(|previous| previous.login.same_route(login))
                && (previous.status == Status::Expired && status != Status::Expired
                    // A routine refresh must not interrupt an active subscription.
                    || previous.status == Status::Connected && status == Status::Checking
                    || previous.status == status && previous.error == error)
            {
                return;
            }
            state.connections.insert(
                login.key.clone(),
                Connection {
                    login: login.clone(),
                    status,
                    error,
                },
            );
        }
        self.snapshot();
    }

    fn require(&self, login: &Workspace) -> Result<()> {
        if !self.current(login) {
            return Err(ServiceError::new("The server account changed. Connect again."));
        }
        if let Some(reason) = login.unavailable() {
            return Err(ServiceError::new(reason));
        }
        if !self.valid(login) {
            self.connection(login, Status::Expired, None);
            return Err(ServiceError::new("Sign in to this server from Outpost Desktop.").with_status(401));
        }
        Ok(())
    }

    /// Fail when the app is quitting.
    fn alive(&self) -> Result<()> {
        match self.lifetime.is_cancelled() {
            true => Err(api::aborted()),
            false => Ok(()),
        }
    }

    /// A request with the login's token. The login is checked before and after it,
    /// and its answer sets the server's status: refused, expired; unreachable, offline.
    /// `signal` cancels it, as quitting does.
    pub(super) async fn request(
        &self,
        login: &Workspace,
        call: Call,
        signal: Option<&CancellationToken>,
    ) -> Result<Option<Value>> {
        self.require(login)?;
        let signal = signal.unwrap_or(&self.lifetime);
        let result = tokio::select! {
            result = login.request(&self.client, &call) => result,
            () = signal.cancelled() => Err(api::aborted()),
            () = self.lifetime.cancelled() => Err(api::aborted()),
        };
        match result {
            Ok(value) => {
                self.require(login)?;
                self.connection(login, Status::Connected, None);
                Ok(value)
            }
            Err(error) => {
                if !signal.is_cancelled() && !self.lifetime.is_cancelled() && self.current(login) {
                    match error.status {
                        Some(401) => self.connection(login, Status::Expired, None),
                        None => self.connection(login, Status::Offline, Some(error.message.clone())),
                        Some(403 | 412 | 426 | 503) if login.server.is_some() => {
                            self.connection(login, Status::Offline, Some(error.message.clone()))
                        }
                        Some(_) => {}
                    }
                }
                Err(error)
            }
        }
    }

    /// Check the credential once at its public origin, even when it lists
    /// multiple workspaces or the last paired server has gone offline.
    async fn check(&self, saved: &SavedLogin) -> Result<()> {
        let workspaces = saved.workspaces();
        if saved.credential.expires_at <= now_ms() {
            for ws in &workspaces {
                self.connection(ws, Status::Expired, None);
            }
            return Err(ServiceError::new("Sign-in expired.").with_status(401));
        }
        for ws in &workspaces {
            self.connection(ws, Status::Checking, None);
        }
        let directory = tokio::select! {
            result = workspace::check(&self.client, &saved.origin, &saved.credential) => result,
            () = self.lifetime.cancelled() => Err(api::aborted()),
        };
        let directory = match directory {
            Ok(directory) => directory,
            Err(error) => {
                let status = if error.status == Some(401) {
                    Status::Expired
                } else {
                    Status::Offline
                };
                for ws in &workspaces {
                    self.connection(ws, status, Some(error.message.clone()));
                }
                return Err(error);
            }
        };
        if directory != saved.credential.gateway {
            let mut next = saved.clone();
            std::sync::Arc::make_mut(&mut next.credential).gateway = directory;
            self.logins.refresh(saved, next.clone()).await?;
            if self.logins.account(&saved.origin).as_ref() == Some(&next) {
                self.accepted(&next, Some(saved)).await?;
            }
        } else {
            for ws in &workspaces {
                self.connection(ws, Status::Connected, None);
            }
        }
        Ok(())
    }

    /// Wait for a sign-out of the server under way, if any.
    async fn signed_out(&self, origin: &str) -> Result<()> {
        let pending = self.state().signing_out.get(origin).cloned();
        match pending {
            Some(work) => work.await,
            None => Ok(()),
        }
    }

    /// Reuse the server's approved login, or ask for approval in the browser. A link
    /// to a session answers its launch when the login holds.
    pub(super) async fn connect(&self, intent: Entry) -> Result<Option<DesktopLaunch>> {
        let origin = server_origin(&intent.server)?;
        self.signed_out(&origin).await?;
        self.alive()?;
        if let Some(login) = self.logins.account(&origin)
            && intent
                .account_id
                .as_ref()
                .is_none_or(|id| *id == login.credential.account.id)
            && login.credential.expires_at > now_ms()
            && !self.state().connections.values().any(|c| {
                c.login.origin == origin
                    && c.login.credential.token == login.credential.token
                    && c.status == Status::Expired
            })
        {
            let attempt = async {
                // A browser can open a newly paired server before the app refreshes.
                if login.credential.gateway.is_some() || intent.session.is_none() {
                    self.check(&login).await?;
                }
                match &intent.session {
                    Some(session) => self.launch(session, None).await.map(Some),
                    None => Ok(None),
                }
            }
            .await;
            match attempt {
                Err(error) if error.status == Some(401) => {}
                done => return done,
            }
        }
        if self.trust.ensure(&origin).await? {
            self.alive()?;
            // Sign-out can start while a trust prompt is open.
            self.signed_out(&origin).await?;
            self.alive()?;
            if self.trust.has(&origin) {
                self.this()?
                    .start_sign_in(Entry {
                        server: origin,
                        ..intent
                    })
                    .await?;
            }
        }
        Ok(None)
    }

    /// Sign out of a server: stop its sign-in, forget its trust and login, close
    /// what it owned, and revoke the login without waiting for the server.
    pub(super) async fn logout(&self, value: &str) -> Result<()> {
        let origin = workspace::origin(&workspace::address(value)?).to_owned();
        let this = self.this()?;
        let (work, started) = {
            let mut state = self.state();
            match state.signing_out.get(&origin) {
                Some(work) => (work.clone(), false),
                None => {
                    let server = origin.clone();
                    let work = async move {
                        let result = this.clear_login(&server).await;
                        this.state().signing_out.remove(&server);
                        this.snapshot();
                        result
                    }
                    .boxed()
                    .shared();
                    state.signing_out.insert(origin, work.clone());
                    (work, true)
                }
            }
        };
        if started {
            self.snapshot();
        }
        work.await
    }

    async fn clear_login(&self, origin: &str) -> Result<()> {
        self.stop_sign_in(origin).await;
        let login = self.logins.account(origin);
        self.trust.forget(origin).await?;
        if let Some(login) = login {
            self.logins.remove(&login).await?;
            api::revoke(&self.client, &login.origin, &login.credential.token);
            for ws in login.workspaces() {
                self.account_removed(&ws.key, &login.credential.account.id)
                    .await?;
            }
        }
        Ok(())
    }

    /// Check every current login with its server, four at a time. A check already
    /// under way is shared.
    pub(super) async fn check_logins(&self) {
        let Ok(this) = self.this() else { return };
        let work = {
            let mut state = self.state();
            state
                .checking
                .get_or_insert_with(|| {
                    async move {
                        let queue = Semaphore::new(4);
                        let logins: Vec<SavedLogin> = this
                            .logins
                            .accounts()
                            .into_iter()
                            .filter(|login| !this.state().signing_out.contains_key(&login.origin))
                            .filter(|login| !this.is_starting_local_server_for(&login.origin))
                            .collect();
                        futures_util::future::join_all(logins.iter().map(|login| async {
                            let _turn = queue.acquire().await;
                            let _ = this.check(login).await;
                        }))
                        .await;
                        this.state().checking = None;
                    }
                    .boxed()
                    .shared()
                })
                .clone()
        };
        work.await
    }

    /// The session and proxy requests of a signed-in account.
    pub(super) fn session_server(&self, origin: &str, account_id: &str) -> Result<SessionServer<'_>> {
        let login = self
            .logins
            .get(origin)
            .filter(|login| login.credential.account.id == account_id && self.valid(login));
        let login = login
            .ok_or_else(|| ServiceError::new("Sign in to this server account again to manage its sessions."))?;
        Ok(SessionServer::new(self, login))
    }

    /// A fresh launch for the session from the account that owns it.
    pub(super) async fn launch(
        &self,
        session: &SessionRef,
        signal: Option<&CancellationToken>,
    ) -> Result<DesktopLaunch> {
        let login = self
            .logins
            .get(&session.server)
            .filter(|login| login.credential.account.id == session.account_id);
        let login =
            login.ok_or_else(|| ServiceError::new("Sign in to the server account that owns this session."))?;
        let answer = self.request(&login, api::launch_call(session), signal).await?;
        let launch = login.launch(session, answer)?;
        self.update_session_todo_count(&launch.session.key(), launch.pending_prompts);
        Ok(launch)
    }

    /// A login was saved over `previous`: a different account's login is gone.
    pub(super) async fn accepted(&self, login: &SavedLogin, previous: Option<&SavedLogin>) -> Result<()> {
        if let Some(previous) = previous {
            for ws in previous.workspaces() {
                if previous.credential.account.id != login.credential.account.id
                    || !login.credential.owns_server(&login.origin, &ws.key)
                {
                    self.account_removed(&ws.key, &previous.credential.account.id)
                        .await?;
                }
            }
        }
        for ws in login.workspaces() {
            self.connection(&ws, Status::Connected, None);
        }
        Ok(())
    }

    /// An account's login is gone: drop its catalogue rows, creations and lookups,
    /// close its panes and forget its Recent sessions.
    pub(super) async fn account_removed(&self, origin: &str, account_id: &str) -> Result<()> {
        let keep = |session: &SessionRef| session.server != origin || session.account_id != account_id;
        {
            let mut state = self.state();
            if let Some(listing) = &state.listing {
                listing.cancel();
            }
            state.connections.remove(origin);
            state.server_health.remove(origin);
            state.catalogue.retain(|choice| keep(&choice.session));
            state
                .creations
                .retain(|_, creation| creation.origin != origin || creation.account_id != account_id);
            state.lookups.retain(|_, lookup| {
                let owned = lookup.origin == origin && lookup.account_id == account_id;
                if owned {
                    lookup.token.cancel();
                }
                !owned
            });
        }
        let (origin, account_id) = (origin.to_owned(), account_id.to_owned());
        self.panes().remove_account(&move |session: &SessionRef| {
            session.server != origin || session.account_id != account_id
        });
        self.recent.retain(keep).await
    }
}

//! Server accounts and everything the app does with them: first-use trust, browser
//! sign-in and saved logins, the session catalogue and Recent sessions, preferences
//! and local shells, links, and the session and proxy forms.
use outpost_client::{api, auth};
mod catalogue;
mod commands;
mod events;
mod json_store;
mod logins;
mod prefs;
mod recent;
mod servers;
mod sessions;
mod shells;
mod sign_in;
mod status;
#[cfg(test)]
mod tests;
mod trust;

use super::{
    Outbox, ServiceError,
    panes::{Panes, StartPolicy},
    store,
    types::{BoxFuture, DesktopLaunch, PaneHost, RecentEntry, Scrollback, SessionRef},
};
use auth::SessionChoice;
use futures_util::future::Shared;
use logins::LoginStore;
use prefs::Prefs;
use recent::Recent;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, OnceLock, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use trust::Trust;

pub(crate) const LOCAL_SERVER_ORIGIN: &str = "http://127.0.0.1:6620";

pub(crate) fn is_local_server_origin(origin: &str) -> bool {
    matches!(origin, LOCAL_SERVER_ORIGIN | "http://localhost:6620")
}

/// What the accounts ask of the session panes: `Panes`, or a double in tests.
trait PaneSet: Send + Sync {
    fn session(&self, pane: u64) -> Result<SessionRef, ServiceError>;
    fn reconnect(&self, pane: u64);
    fn set_scrollback(&self, scrollback: Scrollback);
    fn remove_account(&self, keep: &(dyn Fn(&SessionRef) -> bool + Send + Sync));
    fn is_open(&self, key: &str) -> bool;
    fn attach(
        &self,
        launch: DesktopLaunch,
        window: Option<u64>,
        slot: Option<u64>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ServiceError>> + Send + '_>>;
}

impl PaneSet for Panes {
    fn session(&self, pane: u64) -> Result<SessionRef, ServiceError> {
        Panes::session(self, pane)
    }
    fn reconnect(&self, pane: u64) {
        Panes::reconnect(self, pane, StartPolicy::StartIfStopped)
    }
    fn set_scrollback(&self, scrollback: Scrollback) {
        Panes::set_scrollback(self, scrollback)
    }
    fn remove_account(&self, keep: &(dyn Fn(&SessionRef) -> bool + Send + Sync)) {
        Panes::remove_account(self, keep)
    }
    fn is_open(&self, key: &str) -> bool {
        Panes::is_open(self, key)
    }
    fn attach(
        &self,
        launch: DesktopLaunch,
        window: Option<u64>,
        slot: Option<u64>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ServiceError>> + Send + '_>> {
        Box::pin(Panes::attach(self, launch, StartPolicy::StartIfStopped, window, slot))
    }
}

pub struct Accounts {
    /// This service's own handle, for work that outlives a call.
    me: Weak<Accounts>,
    outbox: Outbox,
    client: reqwest::Client,
    trust: Arc<Trust>,
    logins: LoginStore,
    recent: Recent,
    prefs: Prefs,
    /// The local shells, as the `prefs` event lists them.
    profiles: Value,
    panes: OnceLock<Arc<dyn PaneSet>>,
    /// Ends every request when the app quits.
    lifetime: CancellationToken,
    /// Recent sessions writes started by panes, finished before the app quits.
    writes: TaskTracker,
    state: Mutex<State>,
}

/// Everything that changes as the app runs, under one lock that is never held
/// across a wait.
#[derive(Default)]
struct State {
    /// Each server's connection status, for the login it was found with.
    connections: HashMap<String, servers::Connection>,
    /// Sign-outs under way, by server; whoever asks again waits for the same one.
    signing_out: HashMap<String, servers::Work<()>>,
    /// The check of every saved login under way, shared by refreshes.
    checking: Option<Shared<BoxFuture<()>>>,
    sign_ins: sign_in::SignIns,
    local_server_running: bool,
    local_server_starting: bool,
    /// The sessions of every signed-in account, as servers last listed them.
    catalogue: Vec<SessionChoice>,
    /// The catalogue load under way; a new refresh cancels it.
    listing: Option<CancellationToken>,
    /// The revision and baseline settings of each pane's session as Edit session loaded it.
    editing: HashMap<u64, sessions::EditingSession>,
    /// Each window's session creation, reusing its request id while the form is
    /// unchanged so a retry recovers a creation the server could not confirm.
    creations: HashMap<u64, commands::Creation>,
    /// Machine, option and directory lookups, one of each kind per window.
    lookups: HashMap<(commands::LookupKind, u64), commands::Lookup>,
    /// Background watchers (catalogue refresh, SSE event streams) started via `begin()`.
    background: bool,
    /// Live `/api/desktop/events` SSE streams per connected server origin.
    event_streams: HashMap<String, (outpost_client::workspace::Workspace, CancellationToken)>,
    /// Per-server history/software/machine health tracked for Desktop attention UI.
    server_health: HashMap<String, status::ServerHealth>,
    serial: u64,
}

impl State {
    fn next_serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }
}

/// Milliseconds since the epoch, as servers write times.
fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

impl Accounts {
    /// Load the profile in `dir` (trust, logins, Recent sessions, preferences) and
    /// send the first `prefs` and `accounts` events.
    pub async fn start_with_local_server(
        outbox: Outbox,
        dir: PathBuf,
        local_server_starting: bool,
    ) -> Result<Arc<Self>, ServiceError> {
        store::create_private_dir(&dir)?;
        let client = api::client()?;
        let trust = Trust::new(dir.join("server-trust.json"), outbox.clone());
        trust.load().await?;
        let logins = LoginStore::new(dir.join("server-logins.json"));
        logins.load(|origin| trust.has(origin)).await?;
        let recent = Recent::new(dir.join("recent-sessions.json"));
        recent.load().await?;
        recent.retain(|session| logins.owns(session)).await?;
        let prefs = Prefs::new(dir.join("preferences.json"));
        prefs.load().await?;
        let profiles = serde_json::to_value(shells::shell_profiles())?;
        let state = State { local_server_starting, ..State::default() };
        let accounts = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            outbox,
            client,
            trust,
            logins,
            recent,
            prefs,
            profiles,
            panes: OnceLock::new(),
            lifetime: CancellationToken::new(),
            writes: TaskTracker::new(),
            state: Mutex::new(state),
        });
        accounts.emit_prefs();
        accounts.snapshot();
        Ok(accounts)
    }

    /// The panes, once they exist: they need the accounts too.
    pub fn attach_panes(&self, panes: Arc<Panes>) {
        self.set_panes(panes);
    }

    fn set_panes(&self, panes: Arc<dyn PaneSet>) {
        let _ = self.panes.set(panes);
    }

    /// After start: check every saved login with its server in the background.
    pub fn begin(self: Arc<Self>) {
        self.state().background = true;
        self.sync_event_streams();
        let watcher = self.clone();
        tokio::spawn(async move { watcher.watch_server_health().await });
        tokio::spawn(async move { self.refresh().await });
    }

    /// Check for the local server while the desktop service is running.
    pub(super) async fn watch_local_server(&self, origin: &str) {
        let watch = async {
            let mut running = false;
            loop {
                let detected = api::local_server_running(&self.client, origin).await;
                if detected != running {
                    running = detected;
                    self.state().local_server_running = running;
                    self.snapshot();
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        };
        let _ = self.lifetime.run_until_cancelled(watch).await;
    }

    /// Every command that is not a pane's.
    pub async fn handle(self: Arc<Self>, command: Value) -> Result<(), ServiceError> {
        self.run(command).await
    }

    /// A pane closed: forget its Edit session.
    pub fn forget_pane(&self, pane: u64) {
        self.state().editing.remove(&pane);
    }

    /// Quitting: refuse open trust prompts, stop lookups and sign-ins.
    pub async fn shutdown(&self) {
        self.trust.refuse_all();
        {
            let mut state = self.state();
            for (_, lookup) in state.lookups.drain() {
                lookup.token.cancel();
            }
            state.creations.clear();
        }
        self.lifetime.cancel();
        self.close_sign_ins();
        self.writes.close();
        self.writes.wait().await;
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Whether the bundled local server is still starting and has not come up yet,
    /// so background checks for it should wait instead of surfacing connection errors.
    pub(super) fn is_starting_local_server_for(&self, origin: &str) -> bool {
        let state = self.state();
        state.local_server_starting && !state.local_server_running && is_local_server_origin(origin)
    }

    fn panes(&self) -> &dyn PaneSet {
        self.panes.get().expect("the panes are attached before commands arrive").as_ref()
    }

    /// This service, for work that outlives the call that starts it.
    fn this(&self) -> Result<Arc<Self>, ServiceError> {
        self.me.upgrade().ok_or_else(|| ServiceError::new("The Outpost session service has stopped."))
    }

    fn emit_prefs(&self) {
        self.outbox.emit("prefs", prefs::event(&self.prefs.get(), &self.profiles));
    }

    /// Send the `accounts` event: the saved accounts, pending sign-ins, Recent
    /// sessions and the catalogue, for accounts still signed in. It is built and sent
    /// under the state lock, so the last one sent is always the newest.
    fn snapshot(&self) {
        let state = self.state();
        let accounts = self.summaries(&state);
        let owns = |session: &SessionRef| self.logins.owns(session);
        let mut recent = self.recent.list(owns);
        let activity_by_id: HashMap<&str, f64> = state
            .catalogue
            .iter()
            .filter(|choice| owns(&choice.session))
            .filter_map(|choice| choice.last_activity_at.map(|at| (choice.id.as_str(), at)))
            .collect();
        for item in &mut recent {
            if let Some(id) = item["id"].as_str()
                && let Some(&at) = activity_by_id.get(id)
            {
                let best = item["lastActivityAt"].as_f64().map_or(at, |prev| prev.max(at));
                item["lastActivityAt"] = json!(best);
            }
        }
        recent.sort_by(|a, b| {
            let ts = |v: &Value| {
                v["lastActivityAt"]
                    .as_f64()
                    .or_else(|| v["lastConnectedAt"].as_f64())
                    .unwrap_or(0.)
            };
            ts(b).total_cmp(&ts(a))
        });
        let mut sessions: Vec<SessionChoice> = state
            .catalogue
            .iter()
            .filter(|choice| owns(&choice.session))
            .map(|choice| {
                let recent_entry = self.recent.get(&choice.id);
                let recent_activity = recent_entry.as_ref().and_then(|e| e.last_activity_at);
                let connected = recent_entry.map_or(0., |e| e.last_connected_at);
                let last_activity_at = match (choice.last_activity_at, recent_activity) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                let last_used_at = last_activity_at
                    .or(choice.last_used_at)
                    .or((connected > 0.).then_some(connected));
                SessionChoice { last_used_at, last_activity_at, ..choice.clone() }
            })
            .collect();
        sessions.sort_by(catalogue::newest_first);
        let health = self.health_snapshot(&state);
        self.outbox.emit(
            "accounts",
            json!({
                "accounts": accounts,
                "signIns": state.sign_ins.summary(),
                "localServerRunning": state.local_server_running,
                "localServerStarting": state.local_server_starting,
                "recent": recent,
                "sessions": sessions,
                "health": health,
            }),
        );
        drop(state);
        self.sync_event_streams();
    }

    /// The account that owns a session the catalogue or Recent sessions knows by key.
    fn known_session(&self, key: &str) -> Option<SessionRef> {
        let listed = self.state().catalogue.iter().find(|choice| choice.id == key).map(|choice| choice.session.clone());
        listed.or_else(|| self.recent.get(key).map(|entry| entry.session))
    }
}

impl PaneHost for Accounts {
    fn owns_session(&self, session: &SessionRef) -> bool {
        self.logins.owns(session)
    }
    fn launch(&self, session: SessionRef) -> BoxFuture<Result<DesktopLaunch, ServiceError>> {
        let this = self.this();
        Box::pin(async move { this?.launch(&session, None).await })
    }
    fn scrollback(&self) -> Scrollback {
        self.prefs.scrollback()
    }
    fn known_tool(&self, session_key: &str) -> Option<String> {
        let listed =
            self.state().catalogue.iter().find(|choice| choice.id == session_key).map(|choice| choice.tool.clone());
        listed.or_else(|| self.recent.get(session_key).map(|entry| entry.tool))
    }
    fn remember_session(&self, entry: RecentEntry) {
        let Ok(this) = self.this() else { return };
        self.writes.spawn(async move {
            match this.recent.remember(entry).await {
                Ok(()) => this.snapshot(),
                Err(error) => super::report(&this.outbox, json!({}), error),
            }
        });
    }
    fn note_activity(&self, session_key: &str, at_ms: f64) {
        self.record_session_activity(session_key, at_ms);
    }
}

impl Accounts {
    pub(super) fn record_session_activity(&self, session_key: &str, at_ms: f64) {
        if !at_ms.is_finite() || at_ms <= 0. {
            return;
        }
        let catalogue_changed = {
            let mut state = self.state();
            if let Some(choice) = state.catalogue.iter_mut().find(|c| c.id == session_key)
                && choice.last_activity_at.is_none_or(|prev| at_ms > prev)
            {
                choice.last_activity_at = Some(at_ms);
                choice.last_used_at = Some(choice.last_used_at.map_or(at_ms, |prev| prev.max(at_ms)));
                true
            } else {
                false
            }
        };
        if catalogue_changed {
            self.snapshot();
        }
        let Ok(this) = self.this() else { return };
        let key = session_key.to_owned();
        self.writes.spawn(async move {
            if let Ok(true) = this.recent.note_activity(&key, at_ms).await {
                this.snapshot();
            }
        });
    }
}

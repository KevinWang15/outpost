//! Unified SQLite-backed Chat Hub:
//! - Session inventory across targets (15s poll while clients open, concurrency cap 3)
//! - Shared `ChatLink` pool
//! - Channels (`@mention`/`@everyone` routing, draft-key dedup, hop/chain limits, streaming file copy)
//! - Deliveries (`chat` + `terminal` state machine, 2s terminal poller, startup crash recovery)
//! - Schedules (one-shot + IANA-zoned cron via `outpost_protocol::cron`, 20s ticker)
//! - Agent MCP tools (`list_machines`, `list_sessions`, `message_session`, `read_session`,
//!   `start_session`, `post_to_channel`, `fetch_file`, `schedule_task`, `list_schedules`, `cancel_schedule`)

use crate::activity_bus::{ActivityBus, LogInput};
use crate::auth::{Deployment, Owner};
use crate::chat::files::ChannelFiles;
use crate::chat::links::{ChatLink, LinkEvent};
use crate::chat::store::ChatStore;
use crate::chat::transcript::{
    channel_prompt, digest_journal, reply_prompt, reply_text, schedule_prompt, session_prompt,
    summary, turn_files,
};
use crate::error::{ServerError, ServerResult};
use crate::machines::Machines;
use crate::sessions::{
    log_session_created, resolve_target, SessionClient, SessionFileClient,
};
use crate::signed::{now_iso, now_ms, Signer};
use dashmap::DashMap;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use outpost_protocol::activity::{
    ActivityState, MAX_URGENT_ALERT_ACTION_LABEL_CHARS, MAX_URGENT_ALERT_BADGE_CHARS,
    MAX_URGENT_ALERT_MESSAGE_CHARS, MAX_URGENT_ALERT_TITLE_CHARS, MAX_URGENT_ALERT_URL_BYTES,
    UrgentAlertStyle,
};
use outpost_protocol::chat::{
    Channel, ChannelInput, ChannelMember, ChannelMessage, ChannelView, ChatEntry, ChatEntryBody,
    ChatHostRequest, ChatOrigin, ChatServerMessage, ChatSession, ChatTarget, Delivery,
    DeliveryRerun, DeliverySource, DeliveryState, DeliveryVia, LinkState, MessageAuthor,
    MessageTurnRef, NoticeLevel, OriginPeer, Schedule, ScheduleCreator, ScheduleInput,
    ScheduleLastRun, ScheduleWhen, SessionRef, CHAT_MAX_CHAIN, CHAT_MAX_CHANNELS, CHAT_MAX_FILES,
    CHAT_MAX_HOPS, CHAT_MAX_MEMBERS, CHAT_MAX_SCHEDULES, CHAT_MAX_SCHEDULE_PROMPT,
    CHAT_MAX_SESSION_SCHEDULES, CHAT_MAX_TEXT, CHAT_MIN_SESSION_SCHEDULE_MINUTES, CHAT_PAGE_SIZE,
    CHAT_SENDS_PER_MINUTE, CHAT_SESSION_STARTS_PER_HOUR, CHAT_THREAD_HOPS,
};
use outpost_protocol::cron::{
    cron_matches, next_schedule_run, parse_cron, schedule_slot_key, shortest_gap_minutes,
    valid_time_zone,
};
use outpost_protocol::files::SessionFile;
use outpost_protocol::harness::{DriverKind, HarnessId};
use outpost_protocol::logs::{LogDetailValue, LogKind, LogLevel};
use outpost_protocol::machine::{TerminalDeliverReply, TerminalDelivery, TerminalDeliveryState};
use outpost_protocol::mentions::{assign_handles, parse_mentions, HandleSubject};
use outpost_protocol::session::{DeliveryMode, Session, SessionInput, SessionStatus};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const POLL_INTERVAL: Duration = Duration::from_secs(15);
const STALE_MS: i64 = 60_000;
const REFRESH_CONCURRENCY: usize = 3;
const FILE_GRANT_LIFETIME_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const YEAR_MS: i64 = 366 * 24 * 60 * 60 * 1000;

pub fn is_chat_agent_tool(tool: &str) -> bool {
    matches!(
        tool,
        "list_machines"
            | "list_sessions"
            | "message_session"
            | "read_session"
            | "start_session"
            | "post_to_channel"
            | "fetch_file"
            | "schedule_task"
            | "list_schedules"
            | "cancel_schedule"
            | "alert_user"
    )
}

pub struct ChatTokens {
    signer: Signer,
}

impl ChatTokens {
    pub fn new(secret: impl Into<String>) -> Self {
        Self { signer: Signer::new(secret, "outpost-chat", 4096) }
    }

    pub fn issue_file_grant(&self, owner: &Owner) -> String {
        self.signer.seal(&json!({
            "v": 2,
            "u": owner.user_id,
            "l": owner.login_id,
            "e": now_ms() + FILE_GRANT_LIFETIME_MS,
        }))
    }

    pub fn authorize(&self, token: &str) -> Option<Owner> {
        let v = self.signer.open(token)?;
        if v.get("v")?.as_u64()? != 2 {
            return None;
        }
        let u = v.get("u")?.as_str()?;
        let l = v.get("l")?.as_str()?;
        let e = v.get("e")?.as_i64()?;
        if u.is_empty() || l.is_empty() || e <= now_ms() {
            return None;
        }
        Some(Owner { user_id: u.to_owned(), login_id: l.to_owned() })
    }
}

pub fn not_stopped(d: &Delivery) -> bool {
    !matches!(d.state, DeliveryState::Done | DeliveryState::Failed)
}

pub fn prompt_key(d: &Delivery) -> String {
    d.id.replace('-', "")
}

pub fn link_key(user_id: &str, r: &SessionRef) -> String {
    format!("{user_id}/{}", r.key())
}

fn delivery_ref(d: &Delivery) -> SessionRef {
    SessionRef { target_id: d.target_id.clone(), session_id: d.session_id.clone() }
}

struct AccountInner {
    owner: Owner,
    clients: HashMap<u64, mpsc::Sender<ChatServerMessage>>,
    sessions: HashMap<String, Vec<Session>>,
    errors: HashMap<String, String>,
    machines: HashMap<String, String>,
    view: Vec<ChatSession>,
    targets: Vec<ChatTarget>,
    refreshed_at_ms: i64,
    refreshing: bool,
    deleted_during_refresh: HashSet<String>,
    view_key: String,
    poller_cancel: Option<CancellationToken>,
}

pub struct AccountState {
    pub user_id: String,
    pub files: ChannelFiles,
    inner: Mutex<AccountInner>,
}

impl AccountState {
    pub fn owner(&self) -> Owner {
        self.inner.lock().owner.clone()
    }

    pub fn broadcast(&self, msg: ChatServerMessage) {
        let senders: Vec<mpsc::Sender<ChatServerMessage>> =
            self.inner.lock().clients.values().cloned().collect();
        for tx in senders {
            let _ = tx.try_send(msg.clone());
        }
    }

    pub fn find_session(&self, r: &SessionRef) -> Option<ChatSession> {
        self.inner
            .lock()
            .view
            .iter()
            .find(|s| s.target_id == r.target_id && s.session.id == r.session_id)
            .cloned()
    }

    pub fn machine_name(&self, target_id: &str) -> String {
        self.inner
            .lock()
            .machines
            .get(target_id)
            .cloned()
            .unwrap_or_else(|| target_id.to_owned())
    }

    pub fn session_label(&self, r: &SessionRef) -> ((String, String), (String, String)) {
        let g = self.inner.lock();
        let mname = g
            .machines
            .get(&r.target_id)
            .cloned()
            .unwrap_or_else(|| r.target_id.clone());
        let sname = g
            .view
            .iter()
            .find(|s| s.target_id == r.target_id && s.session.id == r.session_id)
            .map(|s| s.session.name.clone())
            .unwrap_or_else(|| r.session_id.chars().take(8).collect());
        ((r.target_id.clone(), mname), (r.session_id.clone(), sname))
    }
}

pub struct AttachSnapshot {
    pub account: Arc<AccountState>,
    pub client_id: u64,
    pub rx: mpsc::Receiver<ChatServerMessage>,
    pub channels: Vec<ChannelView>,
    pub schedules: Vec<Schedule>,
    pub deliveries: Vec<Delivery>,
    pub sessions: Vec<ChatSession>,
    pub targets: Vec<ChatTarget>,
}

pub struct ChatHub {
    pub deployment: Arc<Deployment>,
    pub machines: Arc<Machines>,
    pub sessions_client: SessionClient,
    pub files_client: SessionFileClient,
    pub activity: Arc<ActivityBus>,
    pub store: ChatStore,
    pub tokens: ChatTokens,
    pub multiplex_dir: Option<PathBuf>,
    accounts: DashMap<String, Arc<AccountState>>,
    links: DashMap<String, Arc<ChatLink>>,
    next_client_id: AtomicU64,
    sending: Mutex<HashSet<String>>,
    sends_rate: Mutex<HashMap<String, Vec<i64>>>,
    starts_rate: Mutex<HashMap<String, Vec<i64>>>,
    alerts_rate: Mutex<HashMap<String, Vec<i64>>>,
    terminal_work: Notify,
    schedule_ticking: AtomicBool,
    cancel: CancellationToken,
}

impl ChatHub {
    pub fn new(
        deployment: Arc<Deployment>,
        machines: Arc<Machines>,
        activity: Arc<ActivityBus>,
        multiplex_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        let store = ChatStore::new(deployment.db.clone());
        let tokens = ChatTokens::new(deployment.secret.clone());
        Arc::new(Self {
            deployment,
            machines,
            sessions_client: SessionClient,
            files_client: SessionFileClient,
            activity,
            store,
            tokens,
            multiplex_dir,
            accounts: DashMap::new(),
            links: DashMap::new(),
            next_client_id: AtomicU64::new(1),
            sending: Mutex::new(HashSet::new()),
            sends_rate: Mutex::new(HashMap::new()),
            starts_rate: Mutex::new(HashMap::new()),
            alerts_rate: Mutex::new(HashMap::new()),
            terminal_work: Notify::new(),
            schedule_ticking: AtomicBool::new(false),
            cancel: CancellationToken::new(),
        })
    }

    pub fn account(&self, owner: &Owner) -> Arc<AccountState> {
        if let Some(existing) = self.accounts.get(&owner.user_id) {
            existing.inner.lock().owner = owner.clone();
            return existing.value().clone();
        }
        let files_dir = self
            .deployment
            .directory
            .join("channel-files")
            .join(&owner.user_id);
        let acct = Arc::new(AccountState {
            user_id: owner.user_id.clone(),
            files: ChannelFiles::new(files_dir),
            inner: Mutex::new(AccountInner {
                owner: owner.clone(),
                clients: HashMap::new(),
                sessions: HashMap::new(),
                errors: HashMap::new(),
                machines: HashMap::new(),
                view: Vec::new(),
                targets: Vec::new(),
                refreshed_at_ms: 0,
                refreshing: false,
                deleted_during_refresh: HashSet::new(),
                view_key: String::new(),
                poller_cancel: None,
            }),
        });
        let entry = self
            .accounts
            .entry(owner.user_id.clone())
            .or_insert_with(|| acct.clone());
        entry.value().clone()
    }

    pub fn evict_account(&self, user_id: &str) {
        if let Some((_, acct)) = self.accounts.remove(user_id)
            && let Some(pc) = acct.inner.lock().poller_cancel.take()
        {
            pc.cancel();
        }
        let prefix = format!("{user_id}/");
        let keys: Vec<String> = self
            .links
            .iter()
            .filter(|e| e.key().starts_with(&prefix))
            .map(|e| e.key().clone())
            .collect();
        for k in keys {
            if let Some((_, link)) = self.links.remove(&k) {
                link.dispose();
            }
        }
    }

    pub fn start(self: &Arc<Self>) {
        let poller = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = poller.cancel.cancelled() => {}
                _ = poller.poll_terminal_deliveries() => {}
            }
        });
        let this = self.clone();
        tokio::spawn(async move {
            if let Ok(owners) = this.deployment.background_owners().await {
                for owner in owners {
                    let acct = this.account(&owner);
                    let t2 = this.clone();
                    tokio::spawn(async move {
                        let _ = t2.refresh(&acct).await;
                        t2.recover_deliveries(&acct).await;
                    });
                }
            }
            let mut ticker = tokio::time::interval(Duration::from_secs(20));
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = this.cancel.cancelled() => return,
                    _ = ticker.tick() => {
                        this.tick_schedules().await;
                    }
                }
            }
        });
    }

    pub fn close(&self) {
        self.cancel.cancel();
        let all_links: Vec<Arc<ChatLink>> = self.links.iter().map(|e| e.value().clone()).collect();
        self.links.clear();
        for link in all_links {
            link.dispose();
        }
        for entry in self.accounts.iter() {
            if let Some(pc) = entry.value().inner.lock().poller_cancel.take() {
                pc.cancel();
            }
        }
    }

    pub async fn attach(self: &Arc<Self>, owner: &Owner) -> ServerResult<AttachSnapshot> {
        let acct = self.account(owner);
        let client_id = self.next_client_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(256);

        let start_poller = {
            let mut g = acct.inner.lock();
            g.owner = owner.clone();
            g.clients.insert(client_id, tx);
            if g.poller_cancel.is_none() {
                let pc = CancellationToken::new();
                g.poller_cancel = Some(pc.clone());
                Some(pc)
            } else {
                None
            }
        };

        if let Some(pc) = start_poller {
            let this = self.clone();
            let acct_c = acct.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(POLL_INTERVAL);
                interval.tick().await;
                loop {
                    tokio::select! {
                        _ = this.cancel.cancelled() => return,
                        _ = pc.cancelled() => return,
                        _ = interval.tick() => {
                            let _ = this.refresh(&acct_c).await;
                        }
                    }
                }
            });
        }

        // Kick off non-blocking refresh immediately on attach.
        let this = self.clone();
        let acct_c = acct.clone();
        tokio::spawn(async move {
            let _ = this.refresh(&acct_c).await;
        });

        let channels = self.store.list_channel_views(&owner.user_id).await?;
        let (schedules, _) = self.store.list_schedules(&owner.user_id).await?;
        let deliveries = self.store.active_deliveries(&owner.user_id).await?;
        let (sessions, targets) = {
            let g = acct.inner.lock();
            (g.view.clone(), g.targets.clone())
        };

        Ok(AttachSnapshot {
            account: acct,
            client_id,
            rx,
            channels,
            schedules,
            deliveries,
            sessions,
            targets,
        })
    }

    pub fn detach(&self, acct: &AccountState, client_id: u64) {
        let mut g = acct.inner.lock();
        g.clients.remove(&client_id);
        if g.clients.is_empty()
            && let Some(pc) = g.poller_cancel.take()
        {
            pc.cancel();
        }
    }

    // --------------------------------------------------------------------------------------------
    // Session inventory refresh & handle assignment
    // --------------------------------------------------------------------------------------------

    pub fn update_session_todo_count(
        &self,
        owner: &Owner,
        target_id: &str,
        session_id: &str,
        pending_prompts: u32,
    ) {
        let Some(acct) = self.accounts.get(&owner.user_id).map(|e| e.value().clone()) else {
            return;
        };
        let changed = {
            let mut g = acct.inner.lock();
            if let Some(list) = g.sessions.get_mut(target_id)
                && let Some(sess) = list.iter_mut().find(|s| s.id == session_id)
                && sess.pending_prompts != pending_prompts
            {
                sess.pending_prompts = pending_prompts;
                true
            } else {
                false
            }
        };
        if changed {
            self.rebuild_view(&acct);
        }
    }

    pub async fn refresh_for(self: &Arc<Self>, owner: &Owner) -> ServerResult<()> {
        let acct = self.account(owner);
        self.refresh(&acct).await
    }

    pub async fn fresh(self: &Arc<Self>, acct: &Arc<AccountState>) -> ServerResult<()> {
        let stale = now_ms() - acct.inner.lock().refreshed_at_ms > STALE_MS;
        if stale {
            self.refresh(acct).await?;
        }
        Ok(())
    }

    pub async fn refresh(self: &Arc<Self>, acct: &Arc<AccountState>) -> ServerResult<()> {
        {
            let mut g = acct.inner.lock();
            if g.refreshing {
                return Ok(());
            }
            g.refreshing = true;
        }
        let res = self.run_refresh(acct).await;
        {
            let mut g = acct.inner.lock();
            g.deleted_during_refresh.clear();
            g.refreshing = false;
        }
        res
    }

    async fn run_refresh(self: &Arc<Self>, acct: &Arc<AccountState>) -> ServerResult<()> {
        let owner = acct.owner();
        let targets = self.deployment.db.list_targets(owner.user_id.clone()).await?;
        let enrolled: HashSet<String> = targets.iter().map(|t| t.id().to_owned()).collect();
        {
            let mut g = acct.inner.lock();
            g.machines = targets
                .iter()
                .map(|t| (t.id().to_owned(), t.name().to_owned()))
                .collect();
        }

        let sem = Arc::new(Semaphore::new(REFRESH_CONCURRENCY));
        let mut handles = Vec::new();
        for t in targets {
            let tid = t.id().to_owned();
            let permit = sem.clone().acquire_owned().await.ok();
            let this = self.clone();
            let owner_c = owner.clone();
            let acct_c = acct.clone();
            handles.push(tokio::spawn(async move {
                let _p = permit;
                if this.cancel.is_cancelled() {
                    return;
                }
                let res: ServerResult<Vec<Session>> = async {
                    let ctx = resolve_target(
                        &this.deployment,
                        &this.machines,
                        this.multiplex_dir.clone(),
                        &owner_c,
                        &tid,
                    )
                    .await?;
                    this.sessions_client.list(&ctx, None).await
                }
                .await;
                let mut g = acct_c.inner.lock();
                match res {
                    Ok(list) => {
                        let filtered: Vec<Session> = list
                            .into_iter()
                            .filter(|s| {
                                !g.deleted_during_refresh
                                    .contains(&format!("{tid}/{}", s.id))
                            })
                            .collect();
                        g.sessions.insert(tid.clone(), filtered);
                        g.errors.remove(&tid);
                    }
                    Err(err) => {
                        g.errors.insert(tid, err.message);
                    }
                }
            }));
        }
        for h in handles {
            let _ = h.await;
        }

        let todo_counts = self
            .deployment
            .db
            .pending_prompt_counts(owner.user_id.clone(), None)
            .await
            .unwrap_or_default();

        let (listed_ids, active_chat_refs): (HashMap<String, HashSet<String>>, Vec<SessionRef>) = {
            let mut g = acct.inner.lock();
            let valid_keys: HashSet<String> = g.machines.keys().cloned().collect();
            g.sessions.retain(|id, _| valid_keys.contains(id));
            g.refreshed_at_ms = now_ms();
            let mut listed = HashMap::new();
            let mut chat_refs = Vec::new();
            for (tid, list) in &mut g.sessions {
                for s in list.iter_mut() {
                    s.pending_prompts = todo_counts
                        .get(&(tid.clone(), s.id.clone()))
                        .copied()
                        .unwrap_or(0);
                }
            }
            for (tid, list) in &g.sessions {
                if !g.errors.contains_key(tid) {
                    listed.insert(
                        tid.clone(),
                        list.iter().map(|s| s.id.clone()).collect::<HashSet<_>>(),
                    );
                }
                for s in list {
                    if s.driver == Some(DriverKind::Chat)
                        && matches!(
                            s.activity.state,
                            ActivityState::Working | ActivityState::Waiting
                        )
                    {
                        chat_refs.push(SessionRef {
                            target_id: tid.clone(),
                            session_id: s.id.clone(),
                        });
                    }
                }
            }
            (listed, chat_refs)
        };

        self.rebuild_view(acct);
        self.prune_members(acct, |r| {
            if !enrolled.contains(&r.target_id) {
                Some("its machine was removed")
            } else if listed_ids
                .get(&r.target_id)
                .is_some_and(|set| !set.contains(&r.session_id))
            {
                Some("the session was deleted")
            } else {
                None
            }
        })
        .await;

        for r in active_chat_refs {
            let this = self.clone();
            let owner_c = owner.clone();
            tokio::spawn(async move {
                if let Ok(link) = this.link(&owner_c, &r).await {
                    link.ensure(false);
                }
            });
        }
        Ok(())
    }

    fn rebuild_view(&self, acct: &AccountState) {
        let maybe_broadcast: Option<(Vec<ChatSession>, Vec<ChatTarget>)> = {
            let mut g = acct.inner.lock();
            let mut raw: Vec<(String, String, Session)> = Vec::new();
            for (tid, list) in &g.sessions {
                let mname = g
                    .machines
                    .get(tid)
                    .cloned()
                    .unwrap_or_else(|| tid.clone());
                for s in list {
                    raw.push((tid.clone(), mname.clone(), s.clone()));
                }
            }
            let subjects: Vec<HandleSubject<'_>> = raw
                .iter()
                .map(|(tid, mname, s)| HandleSubject {
                    target_id: tid,
                    session_id: &s.id,
                    name: &s.name,
                    target: mname,
                })
                .collect();
            let handles = assign_handles(&subjects);

            let mut view: Vec<ChatSession> = raw
                .into_iter()
                .map(|(tid, mname, mut sess)| {
                    let r = SessionRef { target_id: tid.clone(), session_id: sess.id.clone() };
                    let lkey = link_key(&acct.user_id, &r);
                    if let Some(link) = self.links.get(&lkey)
                        && link.state() == LinkState::Live
                        && let Some(live) = link.info()
                    {
                        sess.activity = live.activity;
                        if live.native_terminal.is_some() {
                            sess.driver = Some(DriverKind::Terminal);
                        } else {
                            sess.driver = Some(DriverKind::Chat);
                            sess.status = SessionStatus::Attached;
                        }
                    }
                    let handle = handles
                        .get(&r.key())
                        .cloned()
                        .unwrap_or_else(|| "session".into());
                    ChatSession { session: sess, target_id: tid, target: mname, handle }
                })
                .collect();
            view.sort_by(|a, b| {
                b.session
                    .last_used_at()
                    .cmp(a.session.last_used_at())
                    .then_with(|| a.session.name.cmp(&b.session.name))
            });

            let mut targets: Vec<ChatTarget> = g
                .machines
                .iter()
                .map(|(id, name)| ChatTarget {
                    id: id.clone(),
                    name: name.clone(),
                    error: g.errors.get(id).cloned(),
                })
                .collect();
            targets.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));

            // Build change-detection key ignoring volatile `observedAt`.
            let key_view: Vec<Value> = view
                .iter()
                .map(|item| {
                    let mut v = serde_json::to_value(item).unwrap_or(Value::Null);
                    if let Some(act) = v.get_mut("activity").and_then(Value::as_object_mut) {
                        act.insert("observedAt".into(), Value::Null);
                    }
                    v
                })
                .collect();
            let key = serde_json::to_string(&(&key_view, &targets)).unwrap_or_default();
            g.view = view.clone();
            g.targets = targets.clone();
            if key == g.view_key {
                None
            } else {
                g.view_key = key;
                Some((view, targets))
            }
        };

        if let Some((sessions, targets)) = maybe_broadcast {
            acct.broadcast(ChatServerMessage::Sessions { sessions, targets });
        }
    }

    // --------------------------------------------------------------------------------------------
    // Shared ChatLink pool
    // --------------------------------------------------------------------------------------------

    pub async fn link(
        self: &Arc<Self>,
        owner: &Owner,
        r: &SessionRef,
    ) -> ServerResult<Arc<ChatLink>> {
        let acct = self.account(owner);
        let key = link_key(&acct.user_id, r);
        if let Some(existing) = self.links.get(&key) {
            return Ok(existing.value().clone());
        }
        let ctx = resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            &r.target_id,
        )
        .await?;
        if let Some(raced) = self.links.get(&key) {
            return Ok(raced.value().clone());
        }

        let hub_changed = self.clone();
        let acct_changed = acct.clone();
        let ref_changed = r.clone();
        let on_changed = Arc::new(move |link: &Arc<ChatLink>, event: LinkEvent| {
            hub_changed.on_link_event(&acct_changed, &ref_changed, link, event);
        });

        let hub_disposed = self.clone();
        let key_disposed = key.clone();
        let on_disposed = Arc::new(move |link: &Arc<ChatLink>| {
            hub_disposed.links.remove_if(&key_disposed, |_, current| Arc::ptr_eq(current, link));
        });

        let link = ChatLink::new(
            key.clone(),
            ctx,
            r.session_id.clone(),
            None,
            on_changed,
            on_disposed,
        );
        Ok(self.links.entry(key).or_insert(link).clone())
    }

    fn on_link_event(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        r: &SessionRef,
        link: &Arc<ChatLink>,
        event: LinkEvent,
    ) {
        match event {
            LinkEvent::Link { state, ref message } => {
                if state == LinkState::Unavailable {
                    let ((mid, mname), (sid, sname)) = acct.session_label(r);
                    let suffix = message
                        .as_deref()
                        .filter(|m| !m.is_empty())
                        .map(|m| format!(": {m}"))
                        .unwrap_or_default();
                    self.activity.record(
                        &acct.owner(),
                        LogInput::info(
                            LogKind::Session,
                            "chat-unavailable",
                            format!("{sname} could not open in chat{suffix}"),
                        )
                        .level(LogLevel::Error)
                        .machine(mid, mname)
                        .session(sid, sname)
                        .detail(
                            "error",
                            message
                                .clone()
                                .map(LogDetailValue::String)
                                .unwrap_or(LogDetailValue::Null),
                        ),
                    );
                }
                self.rebuild_view(acct);
                if matches!(state, LinkState::Stopped | LinkState::Unavailable) {
                    let this = self.clone();
                    let acct_c = acct.clone();
                    let r_c = r.clone();
                    let link_c = link.clone();
                    let msg_c = message.clone();
                    tokio::spawn(async move {
                        this.on_delivery_link_ended(&acct_c, &r_c, &link_c, msg_c)
                            .await;
                        let _ = this.refresh(&acct_c).await;
                    });
                }
            }
            LinkEvent::Info(_) => {
                self.rebuild_view(acct);
            }
            LinkEvent::Journal | LinkEvent::Entry(_) => {
                let snapshot = matches!(event, LinkEvent::Journal);
                if let LinkEvent::Entry(entry) = event
                    && !matches!(entry.body, ChatEntryBody::Queued { key: Some(_), .. }
                        | ChatEntryBody::Started { .. } | ChatEntryBody::Ended { .. }
                        | ChatEntryBody::Unqueued { .. })
                {
                    return;
                }
                let this = self.clone();
                let acct = acct.clone();
                let r = r.clone();
                let link = link.clone();
                tokio::spawn(async move {
                    this.reconcile_deliveries(&acct, &r, &link, snapshot).await;
                });
            }
        }
    }

    // --------------------------------------------------------------------------------------------
    // Deletion fan-out
    // --------------------------------------------------------------------------------------------

    pub async fn session_deleted(self: &Arc<Self>, owner: &Owner, r: &SessionRef) {
        let acct = self.account(owner);
        if let Some((_, link)) = self.links.remove(&link_key(&acct.user_id, r)) {
            link.dispose();
        }
        {
            let mut g = acct.inner.lock();
            if g.refreshing {
                g.deleted_during_refresh.insert(r.key());
            }
            if let Some(list) = g.sessions.get_mut(&r.target_id) {
                list.retain(|s| s.id != r.session_id);
            }
        }
        self.rebuild_view(&acct);
        let key = r.key();
        self.prune_members(&acct, |m| {
            if m.key() == key {
                Some("the session was deleted")
            } else {
                None
            }
        })
        .await;
        self.retire_deliveries(&acct, |d| delivery_ref(d).key() == key, "The session was deleted.")
            .await;
    }

    pub async fn target_deleted(self: &Arc<Self>, owner: &Owner, target_id: &str) {
        let Some(acct) = self.accounts.get(&owner.user_id).map(|e| e.value().clone()) else {
            return;
        };
        let prefix = format!("{}/{target_id}/", acct.user_id);
        let keys: Vec<String> = self
            .links
            .iter()
            .filter(|e| e.key().starts_with(&prefix))
            .map(|e| e.key().clone())
            .collect();
        for k in keys {
            if let Some((_, link)) = self.links.remove(&k) {
                link.dispose();
            }
        }
        {
            let mut g = acct.inner.lock();
            g.sessions.remove(target_id);
            g.machines.remove(target_id);
            g.errors.remove(target_id);
        }
        self.rebuild_view(&acct);
        self.prune_members(&acct, |m| {
            if m.target_id == target_id {
                Some("its machine was removed")
            } else {
                None
            }
        })
        .await;
        self.retire_deliveries(&acct, |d| d.target_id == target_id, "The machine was removed.")
            .await;
    }

    // --------------------------------------------------------------------------------------------
    // Channels
    // --------------------------------------------------------------------------------------------

    async fn post_notice(
        &self,
        acct: &AccountState,
        channel_id: &str,
        level: NoticeLevel,
        text: String,
        root: String,
        key: Option<String>,
    ) {
        let msg = ChannelMessage {
            id: Uuid::new_v4().to_string(),
            channel_id: channel_id.to_owned(),
            at: now_iso(),
            author: MessageAuthor::Outpost { level },
            text,
            mentions: Vec::new(),
            root,
            hop: 0,
            turn: None,
            key,
            files: Vec::new(),
        };
        if let Ok(None) = self.store.append_message_dedup(&msg).await {
            acct.broadcast(ChatServerMessage::Message { message: msg });
        }
    }

    async fn prune_members<F>(self: &Arc<Self>, acct: &Arc<AccountState>, reason: F)
    where
        F: Fn(&SessionRef) -> Option<&'static str>,
    {
        let Ok(channels) = self.store.list_channels(&acct.user_id).await else {
            return;
        };
        for mut ch in channels {
            let mut removed = Vec::new();
            let mut kept = Vec::new();
            for m in ch.members {
                let r = SessionRef {
                    target_id: m.target_id.clone(),
                    session_id: m.session_id.clone(),
                };
                if let Some(why) = reason(&r) {
                    removed.push((m, why));
                } else {
                    kept.push(m);
                }
            }
            if removed.is_empty() {
                continue;
            }
            ch.members = kept;
            for (m, why) in &removed {
                let r = SessionRef {
                    target_id: m.target_id.clone(),
                    session_id: m.session_id.clone(),
                };
                self.post_notice(
                    acct,
                    &ch.id,
                    NoticeLevel::Info,
                    format!("@{} was removed from this channel because {why}.", m.handle),
                    Uuid::new_v4().to_string(),
                    Some(format!("membership:{}", r.key())),
                )
                .await;
                let _ = self.store.delete_cursor(&ch.id, &r.key()).await;
            }
            let _ = self.store.upsert_channel(&acct.user_id, &ch).await;
            let removed_keys: HashSet<String> = removed
                .iter()
                .map(|(m, _)| format!("{}/{}", m.target_id, m.session_id))
                .collect();
            let cid = ch.id.clone();
            self.retire_deliveries(
                acct,
                |d| {
                    matches!(&d.source, DeliverySource::Channel { channel_id, .. } if channel_id == &cid)
                        && removed_keys.contains(&delivery_ref(d).key())
                },
                "The session left the channel.",
            )
            .await;
            if let Ok(Some(view)) = self.store.channel_view(&acct.user_id, &ch.id).await {
                acct.broadcast(ChatServerMessage::Channel { channel: view });
            }
        }
    }

    pub async fn save_channel(
        self: &Arc<Self>,
        owner: &Owner,
        input: ChannelInput,
    ) -> ServerResult<ChannelView> {
        let acct = self.account(owner);
        self.fresh(&acct).await?;
        let existing_list = self.store.list_channels(&owner.user_id).await?;

        let (mut ch, edited, added, removed): (
            Channel,
            bool,
            Vec<ChannelMember>,
            Vec<ChannelMember>,
        ) = match input {
            ChannelInput::Create { name, topic, members } => {
                let clean = validate_channel_name(&name)?;
                if existing_list.iter().any(|c| c.name == clean) {
                    return Err(ServerError::conflict(format!("#{clean} already exists.")));
                }
                if existing_list.len() >= CHAT_MAX_CHANNELS {
                    return Err(ServerError::conflict("Too many channels."));
                }
                let added = resolve_new_members(&acct, &[], &members)?;
                let ch = Channel {
                    id: Uuid::new_v4().to_string(),
                    name: clean,
                    topic: topic.trim().to_owned(),
                    members: added.clone(),
                    created_at: now_iso(),
                };
                (ch, false, added, Vec::new())
            }
            ChannelInput::UpdateDetails { id, name, topic } => {
                let clean = validate_channel_name(&name)?;
                let Some(mut ch) = existing_list.iter().find(|c| c.id == id).cloned() else {
                    return Err(ServerError::not_found("Channel not found."));
                };
                if existing_list.iter().any(|c| c.name == clean && c.id != id) {
                    return Err(ServerError::conflict(format!("#{clean} already exists.")));
                }
                ch.name = clean;
                ch.topic = topic.trim().to_owned();
                (ch, true, Vec::new(), Vec::new())
            }
            ChannelInput::UpdateMembers { id, add, remove } => {
                let Some(mut ch) = existing_list.iter().find(|c| c.id == id).cloned() else {
                    return Err(ServerError::not_found("Channel not found."));
                };
                let remove_keys: HashSet<String> = remove.iter().map(SessionRef::key).collect();
                let mut removed = Vec::new();
                let mut retained = Vec::new();
                for m in ch.members {
                    if remove_keys.contains(&format!("{}/{}", m.target_id, m.session_id)) {
                        removed.push(m);
                    } else {
                        retained.push(m);
                    }
                }
                let added = resolve_new_members(&acct, &retained, &add)?;
                retained.extend(added.clone());
                ch.members = retained;
                (ch, true, added, removed)
            }
        };

        for m in &removed {
            let _ = self
                .store
                .delete_cursor(&ch.id, &format!("{}/{}", m.target_id, m.session_id))
                .await;
        }
        self.store.upsert_channel(&owner.user_id, &ch).await?;

        if edited {
            if !removed.is_empty() {
                let removed_keys: HashSet<String> = removed
                    .iter()
                    .map(|m| format!("{}/{}", m.target_id, m.session_id))
                    .collect();
                let cid = ch.id.clone();
                self.retire_deliveries(
                    &acct,
                    |d| {
                        matches!(&d.source, DeliverySource::Channel { channel_id, .. } if channel_id == &cid)
                            && removed_keys.contains(&delivery_ref(d).key())
                    },
                    "The session left the channel.",
                )
                .await;
            }
            if !added.is_empty() {
                let list = added
                    .iter()
                    .map(|m| format!("@{}", m.handle))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.post_notice(
                    &acct,
                    &ch.id,
                    NoticeLevel::Info,
                    format!("{list} joined the channel."),
                    Uuid::new_v4().to_string(),
                    None,
                )
                .await;
            }
            if !removed.is_empty() {
                let list = removed
                    .iter()
                    .map(|m| format!("@{}", m.handle))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.post_notice(
                    &acct,
                    &ch.id,
                    NoticeLevel::Info,
                    format!("{list} left the channel."),
                    Uuid::new_v4().to_string(),
                    None,
                )
                .await;
            }
        }

        // Refresh `ch` view with read/last timestamps.
        ch.members.sort_by(|a, b| a.handle.cmp(&b.handle));
        let view = self
            .store
            .channel_view(&owner.user_id, &ch.id)
            .await?
            .ok_or_else(|| ServerError::not_found("Channel not found."))?;
        acct.broadcast(ChatServerMessage::Channel { channel: view.clone() });

        let member_list = view
            .channel
            .members
            .iter()
            .map(|m| format!("@{}", m.handle))
            .collect::<Vec<_>>()
            .join(", ");
        let raw_handles = view
            .channel
            .members
            .iter()
            .map(|m| m.handle.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        self.activity.record(
            owner,
            LogInput::info(
                LogKind::Channel,
                if edited { "edited" } else { "created" },
                format!(
                    "#{} was {} with {}",
                    view.channel.name,
                    if edited { "edited" } else { "created" },
                    if member_list.is_empty() { "no members" } else { &member_list }
                ),
            )
            .detail("channel", LogDetailValue::String(view.channel.name.clone()))
            .detail("members", LogDetailValue::String(raw_handles)),
        );
        Ok(view)
    }

    pub async fn delete_channel(self: &Arc<Self>, owner: &Owner, channel_id: &str) -> ServerResult<()> {
        let acct = self.account(owner);
        let Some(removed) = self.store.get_channel(&owner.user_id, channel_id).await? else {
            return Err(ServerError::not_found("Channel not found."));
        };
        let cid = channel_id.to_owned();
        self.retire_deliveries(
            &acct,
            |d| matches!(&d.source, DeliverySource::Channel { channel_id, .. } if channel_id == &cid),
            "The channel was deleted.",
        )
        .await;
        self.store.delete_channel(&owner.user_id, channel_id).await?;
        acct.files.remove_channel(channel_id).await;
        acct.broadcast(ChatServerMessage::ChannelRemoved { channel_id: channel_id.to_owned() });
        self.activity.record(
            owner,
            LogInput::info(
                LogKind::Channel,
                "deleted",
                format!("#{} was deleted", removed.name),
            )
            .detail("channel", LogDetailValue::String(removed.name)),
        );
        Ok(())
    }

    pub async fn channel_history(
        &self,
        owner: &Owner,
        channel_id: &str,
        before: Option<&str>,
    ) -> ServerResult<Value> {
        if self.store.get_channel(&owner.user_id, channel_id).await?.is_none() {
            return Err(ServerError::not_found("Channel not found."));
        }
        let (messages, more) = self
            .store
            .message_page(channel_id, before, CHAT_PAGE_SIZE)
            .await?;
        Ok(json!({ "messages": messages, "more": more }))
    }

    pub async fn mark_read(&self, owner: &Owner, channel_id: &str) -> ServerResult<()> {
        let acct = self.account(owner);
        if self.store.get_channel(&owner.user_id, channel_id).await?.is_none() {
            return Ok(());
        }
        self.store
            .mark_read(&owner.user_id, channel_id, &now_iso())
            .await?;
        if let Some(view) = self.store.channel_view(&owner.user_id, channel_id).await? {
            acct.broadcast(ChatServerMessage::Channel { channel: view });
        }
        Ok(())
    }

    pub async fn post_channel(
        self: &Arc<Self>,
        owner: &Owner,
        channel_id: &str,
        key: String,
        text: String,
        file_ids: Vec<String>,
    ) -> ServerResult<Value> {
        let acct = self.account(owner);
        self.fresh(&acct).await?;
        let Some(channel) = self.store.get_channel(&owner.user_id, channel_id).await? else {
            return Err(ServerError::not_found("Channel not found."));
        };
        let body = text.trim().to_owned();
        if body.is_empty() && file_ids.is_empty() {
            return Err(ServerError::bad_request("Write a message first."));
        }
        if body.len() > CHAT_MAX_TEXT {
            return Err(ServerError::bad_request("The message is too long."));
        }
        let known: Vec<String> = channel.members.iter().map(|m| m.handle.clone()).collect();
        let found = parse_mentions(&body, &known);
        let mentions = if found.everyone { known } else { found.handles };
        let id = Uuid::new_v4().to_string();

        // Check draft_key deduplication BEFORE committing staged files.
        let mut message = ChannelMessage {
            id: id.clone(),
            channel_id: channel_id.to_owned(),
            at: now_iso(),
            author: MessageAuthor::User,
            text: body.clone(),
            mentions: mentions.clone(),
            root: id.clone(),
            hop: 0,
            turn: None,
            key: Some(key.clone()),
            files: Vec::new(),
        };
        if !file_ids.is_empty() {
            message.files = acct.files.commit(channel_id, &file_ids).await?;
        }
        if let Some(existing_id) = self.store.append_message_dedup(&message).await? {
            return Ok(json!({ "messageId": existing_id, "duplicate": true }));
        }

        acct.broadcast(ChatServerMessage::Message { message: message.clone() });
        let mention_text = if mentions.is_empty() {
            String::new()
        } else {
            format!(
                " for {}",
                mentions
                    .iter()
                    .map(|h| format!("@{h}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        self.activity.record(
            owner,
            LogInput::info(
                LogKind::Message,
                "posted",
                format!("You posted in #{}{mention_text}", channel.name),
            )
            .detail("channel", LogDetailValue::String(channel.name.clone()))
            .detail(
                "text",
                LogDetailValue::String(body.chars().take(500).collect()),
            )
            .detail("mentions", LogDetailValue::String(mentions.join(", "))),
        );
        let _ = self.mark_read(owner, channel_id).await;
        self.route_channel_message(&acct, &channel, &message, None)
            .await;
        Ok(json!({ "messageId": id, "duplicate": false }))
    }

    pub async fn stage_channel_file<S, E>(
        &self,
        owner: &Owner,
        channel_id: &str,
        name: &str,
        body: S,
    ) -> ServerResult<SessionFile>
    where
        S: futures_util::Stream<Item = Result<bytes::Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        if self.store.get_channel(&owner.user_id, channel_id).await?.is_none() {
            return Err(ServerError::not_found("Channel not found."));
        }
        let acct = self.account(owner);
        acct.files.stage_stream(name, body).await
    }

    pub async fn list_channel_files(
        &self,
        owner: &Owner,
        channel_id: &str,
    ) -> ServerResult<Vec<SessionFile>> {
        if self.store.get_channel(&owner.user_id, channel_id).await?.is_none() {
            return Err(ServerError::not_found("Channel not found."));
        }
        let acct = self.account(owner);
        acct.files.list(channel_id).await
    }

    pub async fn open_channel_file(
        &self,
        owner: &Owner,
        channel_id: &str,
        file_id: &str,
    ) -> ServerResult<(SessionFile, tokio::fs::File)> {
        if self.store.get_channel(&owner.user_id, channel_id).await?.is_none() {
            return Err(ServerError::not_found("Channel not found."));
        }
        let acct = self.account(owner);
        acct.files.open_file(channel_id, file_id).await
    }

    pub async fn read_channel_file_bounded(
        &self,
        owner: &Owner,
        channel_id: &str,
        file_id: &str,
        limit: u64,
    ) -> ServerResult<(SessionFile, Vec<u8>)> {
        if self.store.get_channel(&owner.user_id, channel_id).await?.is_none() {
            return Err(ServerError::not_found("Channel not found."));
        }
        let acct = self.account(owner);
        acct.files.read_bounded(channel_id, file_id, limit).await
    }

    async fn route_channel_message(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        channel: &Channel,
        message: &ChannelMessage,
        author: Option<&SessionRef>,
    ) {
        let targets: Vec<ChannelMember> = channel
            .members
            .iter()
            .filter(|m| {
                message.mentions.contains(&m.handle)
                    && author.is_none_or(|a| {
                        a.target_id != m.target_id || a.session_id != m.session_id
                    })
            })
            .cloned()
            .collect();
        if targets.is_empty() {
            return;
        }
        let deliveries = self
            .store
            .list_deliveries(&acct.user_id)
            .await
            .unwrap_or_default();
        let chain = deliveries
            .iter()
            .filter(|d| matches!(&d.source, DeliverySource::Channel { root, .. } if root == &message.root))
            .count() as u32;
        if message.hop >= CHAT_MAX_HOPS || chain + targets.len() as u32 > CHAT_MAX_CHAIN {
            self.post_notice(
                acct,
                &channel.id,
                NoticeLevel::Info,
                "Outpost stopped passing the conversation between sessions here. Mention a member to continue.".into(),
                message.root.clone(),
                None,
            )
            .await;
            return;
        }

        for member in targets {
            let member_ref = SessionRef {
                target_id: member.target_id.clone(),
                session_id: member.session_id.clone(),
            };
            if let Some(busy) = deliveries.iter().find(|d| {
                not_stopped(d)
                    && matches!(&d.source, DeliverySource::Channel { channel_id, .. } if channel_id == &channel.id)
                    && delivery_ref(d).key() == member_ref.key()
            }).cloned() {
                let rerun = DeliveryRerun { root: message.root.clone(), hop: message.hop };
                if busy.rerun.as_ref() == Some(&rerun)
                    || self.update_delivery(acct, &busy.id, None, move |d| d.rerun = Some(rerun))
                    .await.is_some()
                {
                    continue;
                }
            }
            let delivery = new_delivery(
                &member_ref,
                DeliverySource::Channel {
                    channel_id: channel.id.clone(),
                    root: message.root.clone(),
                    hop: message.hop,
                    through: None,
                },
                None,
                None,
            );
            if self.add_delivery(acct, &delivery).await.is_ok() {
                let this = self.clone();
                let acct_c = acct.clone();
                tokio::spawn(async move {
                    this.deliver_channel(&acct_c, delivery).await;
                });
            }
        }
    }

    async fn deliver_channel(self: &Arc<Self>, acct: &Arc<AccountState>, delivery: Delivery) {
        let DeliverySource::Channel { channel_id, root, hop, .. } = delivery.source.clone() else {
            return;
        };
        let channel = self
            .store
            .get_channel(&acct.user_id, &channel_id)
            .await
            .ok()
            .flatten();
        let member = channel.as_ref().and_then(|ch| {
            ch.members
                .iter()
                .find(|m| m.target_id == delivery.target_id && m.session_id == delivery.session_id)
                .cloned()
        });
        let (Some(channel), Some(member)) = (channel, member) else {
            self.fail_delivery(acct, delivery, "The channel or member was removed.")
                .await;
            return;
        };
        let member_key = format!("{}/{}", member.target_id, member.session_id);
        let cursor = self
            .store
            .get_cursor(&channel.id, &member_key)
            .await
            .ok()
            .flatten();
        let recent = self
            .store
            .messages_since(&channel.id, cursor.as_deref())
            .await
            .unwrap_or_default();
        let delta: Vec<ChannelMessage> = recent
            .into_iter()
            .filter(|m| {
                !matches!(
                    &m.author,
                    MessageAuthor::Session { target_id, session_id, .. }
                    if target_id == &member.target_id && session_id == &member.session_id
                )
            })
            .collect();
        if delta.is_empty() {
            self.update_delivery(acct, &delivery.id, None, |d| d.state = DeliveryState::Done).await;
            return;
        }
        let last_id = delta.last().map(|m| m.id.clone());
        let trigger = delta
            .iter()
            .rev()
            .find(|m| m.mentions.contains(&member.handle))
            .unwrap_or_else(|| delta.last().unwrap());

        let (attached_files, missing) = self
            .copy_member_files(acct, &channel, &delivery_ref(&delivery), &delta)
            .await;

        let prompt = channel_prompt(&channel, &member.handle, &delta, &missing);
        let origin = ChatOrigin::Channel {
            channel_id: channel.id.clone(),
            channel: channel.name,
            message_id: trigger.id.clone(),
            summary: summary(&trigger.text),
        };
        if let Some(prepared) = self.update_delivery(acct, &delivery.id, None, move |d| {
            if d.state == DeliveryState::Pending && d.prompt.is_none() {
                d.source = DeliverySource::Channel { channel_id, root, hop, through: last_id };
                d.prompt = Some(prompt);
                d.files = attached_files;
                d.origin = Some(origin);
            }
        }).await {
            self.dispatch(acct, prepared);
        }
    }

    /// True end-to-end streaming file forwarding into the recipient session's machine store.
    async fn copy_member_files(
        &self,
        acct: &AccountState,
        channel: &Channel,
        member: &SessionRef,
        messages: &[ChannelMessage],
    ) -> (Vec<String>, Vec<String>) {
        let mut files = Vec::new();
        let mut missing = Vec::new();
        let owner = acct.owner();
        let dest_ctx = match resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            &owner,
            &member.target_id,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                for m in messages.iter().rev() {
                    for f in &m.files {
                        missing.push(format!("{} ({})", f.name, e.message));
                    }
                }
                return (files, missing);
            }
        };

        for msg in messages.iter().rev() {
            for f in &msg.files {
                if files.len() >= CHAT_MAX_FILES {
                    missing.push(format!("{} (more than {CHAT_MAX_FILES} files)", f.name));
                    continue;
                }
                let copied: ServerResult<SessionFile> = match &msg.author {
                    MessageAuthor::Session { target_id, session_id, .. } => {
                        let src_ctx = resolve_target(
                            &self.deployment,
                            &self.machines,
                            self.multiplex_dir.clone(),
                            &owner,
                            target_id,
                        )
                        .await;
                        match src_ctx {
                            Ok(sc) => {
                                match self
                                    .files_client
                                    .open_read_stream(&sc, session_id, &f.id, None)
                                    .await
                                {
                                    Ok((meta, stream)) => {
                                        self.files_client
                                            .receive_stream(
                                                &dest_ctx,
                                                &member.session_id,
                                                &f.name,
                                                meta.size,
                                                stream,
                                                None,
                                            )
                                            .await
                                    }
                                    Err(e) => Err(e),
                                }
                            }
                            Err(e) => Err(e),
                        }
                    }
                    _ => match acct.files.open_file(&channel.id, &f.id).await {
                        Ok((meta, file)) => {
                            let stream = ReaderStream::with_capacity(file, 64 * 1024);
                            self.files_client
                                .receive_stream(
                                    &dest_ctx,
                                    &member.session_id,
                                    &f.name,
                                    meta.size,
                                    stream,
                                    None,
                                )
                                .await
                        }
                        Err(e) => Err(e),
                    },
                };
                match copied {
                    Ok(stored) => files.push(stored.id),
                    Err(e) => missing.push(format!("{} ({})", f.name, e.message)),
                }
            }
        }
        (files, missing)
    }

    // --------------------------------------------------------------------------------------------
    // Deliveries (Chat + Terminal state machine)
    // --------------------------------------------------------------------------------------------

    async fn add_delivery(&self, acct: &AccountState, delivery: &Delivery) -> ServerResult<()> {
        self.store.insert_delivery(&acct.user_id, delivery).await?;
        acct.broadcast(ChatServerMessage::Delivery { delivery: delivery.clone() });
        Ok(())
    }

    async fn update_delivery(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        id: &str,
        reply: Option<Delivery>,
        change: impl FnOnce(&mut Delivery) + Send + 'static,
    ) -> Option<Delivery> {
        let (previous, delivery) = match self.store.update_delivery(&acct.user_id, id, reply.clone(), change).await {
            Ok(result) => result?,
            Err(e) => {
                tracing::error!(delivery = id, error = %e.message, "Could not persist delivery");
                return None;
            }
        };
        acct.broadcast(ChatServerMessage::Delivery { delivery: delivery.clone() });
        if let Some(reply) = reply {
            acct.broadcast(ChatServerMessage::Delivery { delivery: reply.clone() });
            self.dispatch(acct, reply);
        }
        if delivery.state != previous {
            self.log_delivery(acct, &delivery).await;
        }
        Some(delivery)
    }

    async fn log_delivery(&self, acct: &AccountState, delivery: &Delivery) {
        if matches!(delivery.state, DeliveryState::Pending | DeliveryState::Running) {
            return;
        }
        let r = delivery_ref(delivery);
        let session = acct.find_session(&r);
        let (channel_name, member_info) = match &delivery.source {
            DeliverySource::Channel { channel_id, .. } => {
                let ch = self
                    .store
                    .get_channel(&acct.user_id, channel_id)
                    .await
                    .ok()
                    .flatten();
                let mem = ch.as_ref().and_then(|c| {
                    c.members
                        .iter()
                        .find(|m| m.target_id == r.target_id && m.session_id == r.session_id)
                        .cloned()
                });
                (ch.map(|c| c.name), mem)
            }
            _ => (None, None),
        };
        let sname = session
            .as_ref()
            .map(|s| s.session.name.clone())
            .or_else(|| member_info.as_ref().map(|m| m.name.clone()))
            .unwrap_or_else(|| "A session".into());
        let to = session
            .as_ref()
            .map(|s| format!("@{}", s.handle))
            .or_else(|| member_info.as_ref().map(|m| format!("@{}", m.handle)))
            .unwrap_or_else(|| sname.clone());
        let from = match &delivery.source {
            DeliverySource::Channel { .. } => {
                format!("#{}", channel_name.as_deref().unwrap_or("a channel"))
            }
            DeliverySource::Session { from, .. } => format!("@{}", from.handle),
            DeliverySource::Schedule { schedule_id } => {
                let sched_name = self
                    .store
                    .list_schedules(&acct.user_id)
                    .await
                    .ok()
                    .and_then(|(list, _)| {
                        list.into_iter()
                            .find(|s| s.id == *schedule_id)
                            .map(|s| s.name)
                    })
                    .unwrap_or_default();
                format!("the schedule {sched_name}").trim().to_owned()
            }
        };
        let is_reply = matches!(&delivery.source, DeliverySource::Session { reply: true, .. });
        let what = if is_reply { "a reply" } else { "a message" };
        let msg = match delivery.state {
            DeliveryState::Sent => format!("Sending {what} from {from} to {to}"),
            DeliveryState::Done if is_reply => format!("{to} took the reply from {from}"),
            DeliveryState::Done => format!("{to} answered {what} from {from}"),
            DeliveryState::Failed => format!(
                "{to} could not take {what} from {from}: {}",
                delivery.error.as_deref().unwrap_or("unknown error")
            ),
            _ => return,
        };
        let ev_type = match delivery.state {
            DeliveryState::Sent => "delivered",
            DeliveryState::Done => "answered",
            DeliveryState::Failed => "failed",
            _ => return,
        };
        let mut input = LogInput::info(LogKind::Message, ev_type, msg)
            .level(if delivery.state == DeliveryState::Failed {
                LogLevel::Error
            } else {
                LogLevel::Info
            })
            .machine(&delivery.target_id, acct.machine_name(&delivery.target_id))
            .session(&delivery.session_id, &sname)
            .detail("delivery", LogDetailValue::String(delivery.id.clone()))
            .detail(
                "source",
                LogDetailValue::String(
                    match &delivery.source {
                        DeliverySource::Channel { .. } => "channel",
                        DeliverySource::Session { .. } => "session",
                        DeliverySource::Schedule { .. } => "schedule",
                    }
                    .into(),
                ),
            )
            .detail("from", LogDetailValue::String(from))
            .detail("to", LogDetailValue::String(to))
            .detail(
                "via",
                match delivery.via {
                    Some(DeliveryVia::Chat) => LogDetailValue::String("chat".into()),
                    Some(DeliveryVia::Terminal) => LogDetailValue::String("terminal".into()),
                    None => LogDetailValue::Null,
                },
            );
        if let Some(cname) = channel_name {
            input = input.detail("channel", LogDetailValue::String(cname));
        }
        if let Some(ref err) = delivery.error {
            input = input.detail("error", LogDetailValue::String(err.clone()));
        }
        self.activity.record(&acct.owner(), input);
    }

    fn dispatch(self: &Arc<Self>, acct: &Arc<AccountState>, delivery: Delivery) {
        if self.cancel.is_cancelled() || !not_stopped(&delivery) {
            return;
        }
        let id = delivery.id.clone();
        if !self.sending.lock().insert(id.clone()) {
            return;
        }
        let hub = self.clone();
        let acct = acct.clone();
        tokio::spawn(async move {
            hub.send_delivery(&acct, delivery).await;
            hub.sending.lock().remove(&id);
        });
    }

    async fn send_delivery(self: &Arc<Self>, acct: &Arc<AccountState>, mut delivery: Delivery) {
        let (Some(prompt), Some(origin)) = (delivery.prompt.clone(), delivery.origin.clone())
        else {
            self.fail_delivery(acct, delivery, "The message was not prepared for delivery.")
                .await;
            return;
        };
        let r = delivery_ref(&delivery);
        let supports_terminal = acct
            .find_session(&r)
            .is_none_or(|s| s.session.tool.supports_terminal());
        let live_chat = self.links.get(&link_key(&acct.user_id, &r)).is_some_and(|link| {
            link.state() == LinkState::Live
                && link.info().is_some_and(|info| info.native_terminal.is_none())
        });
        let prefer_terminal = delivery.via == Some(DeliveryVia::Terminal)
            || (delivery.via.is_none() && supports_terminal && !live_chat);
        if prefer_terminal {
            let allow_chat_fallback = delivery.via.is_none();
            let allow_start = delivery.via.is_none() && supports_terminal;
            match self
                .send_terminal_delivery(
                    acct,
                    delivery,
                    prompt.clone(),
                    allow_start,
                    allow_chat_fallback,
                )
                .await
            {
                Some(fallback) => delivery = fallback,
                None => return,
            }
        }

        let owner = acct.owner();
        let link = match self.link(&owner, &r).await {
            Ok(l) => l,
            Err(e) => {
                self.fail_delivery(acct, delivery, &e.message).await;
                return;
            }
        };
        link.hold(&delivery.id);
        link.ensure(true);

        let timeout = Duration::from_secs(180);
        let instance = match link.wait_live(timeout).await {
            Ok(instance) => instance,
            Err(error) => {
                self.fail_delivery(acct, delivery, &error).await;
                return;
            }
        };
        // The cached inventory can predate a terminal starting. A terminal's
        // chat view accepts viewer prompts only, so use its actual queue.
        if delivery.state == DeliveryState::Pending
            && link.info().is_some_and(|info| info.native_terminal.is_some())
        {
            link.release(&delivery.id);
            let _ = self
                .send_terminal_delivery(acct, delivery, prompt, false, false)
                .await;
            return;
        }
        // Persist the host before writing. Only this instance can deduplicate a retry.
        if delivery.state == DeliveryState::Pending {
            let host = instance.clone();
            let Some(sent) = self.update_delivery(acct, &delivery.id, None, move |d| {
                if d.state == DeliveryState::Pending {
                    d.state = DeliveryState::Sent;
                    d.host = Some(host);
                    d.via = Some(DeliveryVia::Chat);
                }
            }).await else {
                link.release(&delivery.id);
                return;
            };
            delivery = sent;
        }
        if delivery.host.as_ref() != Some(&instance) {
            self.fail_delivery(acct, delivery, "The session restarted before confirming the message. It may not have run.").await;
            return;
        }
        let req_id = Uuid::new_v4().to_string();
        let req = ChatHostRequest::Prompt {
            id: req_id.clone(),
            key: Some(prompt_key(&delivery)),
            origin,
            prompt: vec![json!({ "type": "text", "text": prompt })],
            files: delivery.files.clone(),
        };
        let result = link.request(req, req_id, timeout, Some(&instance)).await;
        if self.cancel.is_cancelled() {
            return;
        }
        if result.unknown {
            // A fresh welcome reconciles a dropped connection. A live timeout
            // must also settle even if there is no subsequent reconnect.
            if link.state() == LinkState::Live {
                let entries = link.journal_entries();
                if let Some(turn) = delivery_turn(&delivery, &entries) {
                    self.adopt_delivery(acct, delivery, &entries, turn).await;
                } else {
                    self.fail_delivery(acct, delivery, "The chat did not confirm this message. Check before retrying.").await;
                }
            }
        } else if !result.ok {
            self.fail_delivery(acct, delivery, result.message.as_deref()
                .unwrap_or("The session did not accept the message.")).await;
        } else if let Some(turn) = result.data.as_ref()
            .and_then(|d| d.get("turn")).and_then(Value::as_str)
        {
            self.adopt_delivery(acct, delivery, &link.journal_entries(), turn.to_owned()).await;
        } else {
            self.fail_delivery(acct, delivery, "The chat did not return a turn.").await;
        }
    }

    /// Send `delivery` through the session's terminal driver (auto-starting it when `allow_start`
    /// is set). Returns `Some(delivery)` reset to `Pending` when the machine declined delivery
    /// before queueing and the caller should fall back to Chat (e.g. session already running in
    /// Chat, chat-only tool, or an older machine without terminal auto-start).
    async fn send_terminal_delivery(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        delivery: Delivery,
        prompt: String,
        allow_start: bool,
        allow_chat_fallback: bool,
    ) -> Option<Delivery> {
        let owner = acct.owner();
        let ctx = match resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            &owner,
            &delivery.target_id,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                self.fail_delivery(acct, delivery, &e.message).await;
                return None;
            }
        };
        let Some(delivery) = self.update_delivery(acct, &delivery.id, None, |d| {
            if d.state == DeliveryState::Pending {
                d.state = DeliveryState::Sent;
                d.via = Some(DeliveryVia::Terminal);
            }
        }).await else { return None };
        match self.sessions_client.deliver(
            &ctx,
            &delivery.session_id,
            &prompt_key(&delivery),
            &prompt,
            &delivery.files,
            allow_start,
        ).await {
            Ok(TerminalDeliverReply::Accepted(progress)) => {
                self.apply_terminal_progress(acct, delivery, progress).await
            }
            Ok(TerminalDeliverReply::UseChat { use_chat: true }) if allow_chat_fallback => {
                return self
                    .update_delivery(acct, &delivery.id, None, |d| {
                        if d.state == DeliveryState::Sent && d.via == Some(DeliveryVia::Terminal) {
                            d.state = DeliveryState::Pending;
                            d.via = None;
                        }
                    })
                    .await;
            }
            Ok(TerminalDeliverReply::UseChat { .. }) => {
                self.fail_delivery(acct, delivery, "The session is running in chat.")
                    .await;
            }
            // Compatibility with pre-1.1.7 machine daemons that ignore `start: true`.
            Err(e)
                if allow_chat_fallback
                    && e.status == axum::http::StatusCode::CONFLICT
                    && e.message == "The session is no longer running in a terminal." =>
            {
                return self
                    .update_delivery(acct, &delivery.id, None, |d| {
                        if d.state == DeliveryState::Sent && d.via == Some(DeliveryVia::Terminal) {
                            d.state = DeliveryState::Pending;
                            d.via = None;
                        }
                    })
                    .await;
            }
            Err(e) if e.status.is_client_error() && e.status.as_u16() != 408 => {
                self.fail_delivery(acct, delivery, &e.message).await;
            }
            // The machine may have accepted the prompt. Query the receipt by key,
            // never paste it again on the strength of a lost RPC response.
            Err(_) => {}
        }
        self.terminal_work.notify_one();
        None
    }

    /// A notification during the last scan stays pending for the next wait.
    async fn poll_terminal_deliveries(self: &Arc<Self>) {
        loop {
            self.terminal_work.notified().await;
            while self.poll_terminal_deliveries_once().await > 0 {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }

    async fn poll_terminal_deliveries_once(self: &Arc<Self>) -> usize {
        let mut active = 0usize;
        let accts: Vec<Arc<AccountState>> =
            self.accounts.iter().map(|e| e.value().clone()).collect();
        for acct in accts {
            let Ok(list) = self.store.active_deliveries(&acct.user_id).await else {
                active += 1;
                continue;
            };
            let mut by_session: HashMap<String, Vec<Delivery>> = HashMap::new();
            for d in list {
                if d.via == Some(DeliveryVia::Terminal) {
                    active += 1;
                    if self.sending.lock().contains(&d.id) {
                        continue;
                    }
                    by_session
                        .entry(delivery_ref(&d).key())
                        .or_default()
                        .push(d);
                }
            }
            for group in by_session.into_values() {
                // The terminal accepts up to 100 keys per receipt query.
                for group in group.chunks(100) {
                    let target_id = group[0].target_id.clone();
                    let session_id = group[0].session_id.clone();
                    let keys: Vec<String> = group.iter().map(prompt_key).collect();
                    let owner = acct.owner();
                    let res: ServerResult<Vec<TerminalDelivery>> = async {
                        let ctx = resolve_target(
                            &self.deployment,
                            &self.machines,
                            self.multiplex_dir.clone(),
                            &owner,
                            &target_id,
                        )
                        .await?;
                        self.sessions_client
                            .deliveries(&ctx, &session_id, &keys)
                            .await
                    }
                    .await;
                    match res {
                        Ok(found) => {
                            for d in group.iter().cloned() {
                                let pk = prompt_key(&d);
                                if let Some(p) = found.iter().find(|item| item.key == pk) {
                                    self.apply_terminal_progress(&acct, d, p.clone()).await;
                                } else {
                                    self.fail_delivery(
                                        &acct,
                                        d,
                                        "The terminal has no receipt for this message. Check before retrying.",
                                    )
                                    .await;
                                }
                            }
                        }
                        Err(e) if matches!(e.status.as_u16(), 404 | 409 | 410) => {
                            for d in group.iter().cloned() {
                                self.fail_delivery(&acct, d, &e.message).await;
                            }
                        }
                        Err(_) => {}
                    }
                }
            }
        }
        active
    }

    async fn apply_terminal_progress(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        delivery: Delivery,
        progress: TerminalDelivery,
    ) {
        if !not_stopped(&delivery) {
            return;
        }
        match progress.state {
            TerminalDeliveryState::Waiting => {}
            TerminalDeliveryState::Typed => {
                if delivery.state != DeliveryState::Running {
                    self.update_delivery(acct, &delivery.id, None, |d| d.state = DeliveryState::Running).await;
                }
            }
            TerminalDeliveryState::Done => {
                self.complete_delivery(
                    acct,
                    delivery,
                    Some(("end_turn".into(), None)),
                    progress.reply.unwrap_or_default(),
                    progress.files,
                )
                .await;
            }
            TerminalDeliveryState::Failed => {
                self.fail_delivery(
                    acct,
                    delivery,
                    progress
                        .error
                        .as_deref()
                        .unwrap_or("The session did not reply."),
                )
                .await;
            }
        }
    }

    async fn adopt_delivery(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        delivery: Delivery,
        entries: &[ChatEntry],
        turn: String,
    ) {
        let started = entries.iter().any(|e| {
            matches!(&e.body, ChatEntryBody::Started { turn: t } if t == &turn)
        });
        if delivery.turn.is_none() || (started && delivery.state == DeliveryState::Sent) {
            let adopted = turn.clone();
            self.update_delivery(acct, &delivery.id, None, move |d| {
                if d.turn.is_none() {
                    d.turn = Some(adopted);
                    d.prompt = None;
                }
                if started {
                    d.state = DeliveryState::Running;
                }
            }).await;
        }
        if entries.iter().any(|e| matches!(&e.body, ChatEntryBody::Unqueued { turn: t } if t == &turn)) {
            self.fail_delivery(acct, delivery, "The message was removed from the queue.").await;
        } else if let Some(stop) = entries.iter().find_map(|e| match &e.body {
            ChatEntryBody::Ended { turn: t, stop_reason, error } if t == &turn => {
                Some((stop_reason.clone(), error.clone()))
            }
            _ => None,
        }) {
            let text = reply_text(entries, &turn, 16_000);
            let files = turn_files(entries, &turn);
            self.complete_delivery(acct, delivery, Some(stop), text, files).await;
        }
    }

    async fn complete_delivery(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        delivery: Delivery,
        stop: Option<(String, Option<String>)>,
        text: String,
        files: Vec<SessionFile>,
    ) {
        if !not_stopped(&delivery) {
            return;
        }
        if matches!(delivery.source, DeliverySource::Session { .. })
            && let Some((reason, error)) = &stop
            && reason == "error"
        {
            self.fail_delivery(acct, delivery, error.as_deref().unwrap_or("The turn failed.")).await;
            return;
        }
        let error = stop.as_ref().and_then(|(_, e)| e.clone());
        let reply = self.session_reply(acct, &delivery, &text, stop.as_ref(), None);
        let Some(delivery) = self.update_delivery(acct, &delivery.id, reply, move |d| {
            d.state = DeliveryState::Done;
            d.error = error;
            d.prompt = None;
        }).await else { return };
        self.release_delivery(acct, &delivery);

        match delivery.source.clone() {
            DeliverySource::Channel { channel_id, root, hop, through } => {
                self.handle_channel_reply(acct, &delivery, &channel_id, &root, hop, through, stop, text, files)
                    .await;
            }
            DeliverySource::Schedule { schedule_id } => {
                let ok = stop.as_ref().is_some_and(|(r, _)| r == "end_turn");
                let msg = stop.and_then(|(_, e)| e);
                self.schedule_ran(acct, &schedule_id, ok, msg).await;
            }
            DeliverySource::Session { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_channel_reply(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        delivery: &Delivery,
        channel_id: &str,
        root: &str,
        hop: u32,
        through: Option<String>,
        stop: Option<(String, Option<String>)>,
        text: String,
        files: Vec<SessionFile>,
    ) {
        let Some(channel) = self
            .store
            .get_channel(&acct.user_id, channel_id)
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        let Some(member) = channel
            .members
            .iter()
            .find(|m| m.target_id == delivery.target_id && m.session_id == delivery.session_id)
            .cloned()
        else {
            return;
        };
        if let Some(th) = through {
            let _ = self
                .store
                .set_cursor(&channel.id, &format!("{}/{}", member.target_id, member.session_id), &th)
                .await;
        }
        match stop.as_ref().map(|(r, _)| r.as_str()) {
            Some("cancelled") => {
                self.post_notice(
                    acct,
                    &channel.id,
                    NoticeLevel::Info,
                    format!("@{} stopped without replying.", member.handle),
                    root.to_owned(),
                    None,
                )
                .await;
            }
            Some("error") => {
                let err = stop
                    .as_ref()
                    .and_then(|(_, e)| e.as_deref())
                    .unwrap_or("unknown error");
                self.post_notice(
                    acct,
                    &channel.id,
                    NoticeLevel::Warning,
                    format!("@{} failed: {err}", member.handle),
                    root.to_owned(),
                    None,
                )
                .await;
            }
            _ if text.is_empty() && files.is_empty() => {
                self.post_notice(
                    acct,
                    &channel.id,
                    NoticeLevel::Info,
                    format!("@{} finished without a reply.", member.handle),
                    root.to_owned(),
                    None,
                )
                .await;
            }
            _ => {
                let known: Vec<String> = channel.members.iter().map(|m| m.handle.clone()).collect();
                let found = parse_mentions(&text, &known);
                let mentions = if found.everyone { known } else { found.handles };
                let msg = ChannelMessage {
                    id: Uuid::new_v4().to_string(),
                    channel_id: channel.id.clone(),
                    at: now_iso(),
                    author: MessageAuthor::Session {
                        target_id: member.target_id.clone(),
                        session_id: member.session_id.clone(),
                        name: member.name.clone(),
                        handle: member.handle.clone(),
                    },
                    text,
                    mentions,
                    root: root.to_owned(),
                    hop: hop + 1,
                    turn: delivery.turn.as_ref().map(|t| MessageTurnRef {
                        target_id: member.target_id.clone(),
                        session_id: member.session_id.clone(),
                        turn: t.clone(),
                    }),
                    key: None,
                    files,
                };
                if self.store.append_message_dedup(&msg).await.is_ok() {
                    acct.broadcast(ChatServerMessage::Message { message: msg.clone() });
                    let author_ref = SessionRef {
                        target_id: member.target_id.clone(),
                        session_id: member.session_id.clone(),
                    };
                    self.route_channel_message(acct, &channel, &msg, Some(&author_ref))
                        .await;
                }
            }
        }

        if let Some(rerun) = delivery.rerun.clone() {
            let member_ref = SessionRef {
                target_id: member.target_id,
                session_id: member.session_id,
            };
            let next = new_delivery(
                &member_ref,
                DeliverySource::Channel {
                    channel_id: channel.id,
                    root: rerun.root,
                    hop: rerun.hop,
                    through: None,
                },
                None,
                None,
            );
            if self.add_delivery(acct, &next).await.is_ok() {
                let this = self.clone();
                let acct_c = acct.clone();
                tokio::spawn(async move {
                    this.deliver_channel(&acct_c, next).await;
                });
            }
        }
    }

    fn release_delivery(&self, acct: &AccountState, delivery: &Delivery) {
        if let Some(link) = self.links.get(&link_key(&acct.user_id, &delivery_ref(delivery))) {
            link.release(&delivery.id);
        }
    }

    fn session_reply(
        &self,
        acct: &AccountState,
        delivery: &Delivery,
        text: &str,
        stop: Option<&(String, Option<String>)>,
        failure: Option<&str>,
    ) -> Option<Delivery> {
        let DeliverySource::Session { thread_id, hop, from, reply: false } = delivery.source.clone() else {
            return None;
        };
        let r = delivery_ref(delivery);
        let to_ref = SessionRef { target_id: from.target_id, session_id: from.session_id };
        if to_ref == r {
            return None;
        }
        let member = acct.find_session(&r);
        let handle = member
            .as_ref()
            .map(|s| s.handle.clone())
            .unwrap_or_else(|| "session".into());
        let name = member
            .as_ref()
            .map(|s| s.session.name.clone())
            .unwrap_or_else(|| handle.clone());
        let body = if let Some(error) = failure {
            format!("(@{handle} could not reply: {error})")
        } else {
            match stop.map(|(reason, _)| reason.as_str()) {
                Some("end_turn" | "max_tokens") => text.to_owned(),
                other => {
                    let verb = if other == Some("cancelled") { "stopped" } else { "failed" };
                    let suffix = stop.and_then(|(_, e)| e.as_deref())
                        .map(|e| format!(": {e}")).unwrap_or_default();
                    format!("(@{handle} {verb} without replying{suffix}.)")
                }
            }
        };
        Some(new_delivery(
            &to_ref,
            DeliverySource::Session {
                thread_id: thread_id.clone(),
                hop,
                from: ChannelMember {
                    target_id: delivery.target_id.clone(),
                    session_id: delivery.session_id.clone(),
                    name: name.clone(),
                    handle: handle.clone(),
                },
                reply: true,
            },
            Some(reply_prompt(&handle, &body)),
            Some(ChatOrigin::Reply {
                from: OriginPeer {
                    target_id: delivery.target_id.clone(),
                    session_id: delivery.session_id.clone(),
                    name,
                },
                thread_id,
                summary: summary(&body),
            }),
        ))
    }

    async fn fail_delivery(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        delivery: Delivery,
        error: &str,
    ) {
        if self.cancel.is_cancelled() || !not_stopped(&delivery) {
            return;
        }
        let reply = self.session_reply(acct, &delivery, "", None, Some(error));
        let message = error.to_owned();
        let Some(delivery) = self.update_delivery(acct, &delivery.id, reply, move |d| {
            d.state = DeliveryState::Failed;
            d.error = Some(message);
            d.prompt = None;
            d.rerun = None;
        }).await else { return };
        self.release_delivery(acct, &delivery);

        match delivery.source.clone() {
            DeliverySource::Channel { channel_id, root, .. } => {
                if let Ok(Some(ch)) = self.store.get_channel(&acct.user_id, &channel_id).await
                    && let Some(recipient) = ch.members.iter().find(|m| {
                        m.target_id == delivery.target_id && m.session_id == delivery.session_id
                    })
                {
                    self.post_notice(
                        acct,
                        &channel_id,
                        NoticeLevel::Warning,
                        format!("@{} could not reply: {error}", recipient.handle),
                        root,
                        None,
                    )
                    .await;
                }
            }
            DeliverySource::Schedule { schedule_id } => {
                self.schedule_ran(acct, &schedule_id, false, Some(error.to_owned()))
                    .await;
            }
            DeliverySource::Session { .. } => {}
        }
    }

    async fn reconcile_deliveries(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        r: &SessionRef,
        link: &Arc<ChatLink>,
        snapshot: bool,
    ) {
        let Ok(list) = self.store.active_deliveries(&acct.user_id).await else { return };
        let mut deliveries = list.into_iter().filter(|d| {
            d.via != Some(DeliveryVia::Terminal) && d.state != DeliveryState::Pending
                && delivery_ref(d) == *r
        }).peekable();
        if deliveries.peek().is_none() || link.state() != LinkState::Live {
            return;
        }
        let journal = link.journal_snapshot();
        for d in deliveries {
            let turn = delivery_turn(&d, &journal.entries);
            if let Some(turn) = turn {
                if snapshot && !journal.entries.iter().any(|e| entry_turn(&e.body) == Some(&turn))
                    && (!journal.truncated || d.host != link.instance())
                {
                    self.fail_delivery(acct, d, "The session restarted before replying.").await;
                } else {
                    self.adopt_delivery(acct, d, &journal.entries, turn).await;
                }
            } else if snapshot && !self.sending.lock().contains(&d.id) {
                if d.host.is_some() && d.host == link.instance() && !journal.truncated {
                    self.dispatch(acct, d);
                } else {
                    self.fail_delivery(acct, d, "The chat could not confirm the message. Check before retrying.").await;
                }
            }
        }
    }

    async fn on_delivery_link_ended(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        r: &SessionRef,
        link: &Arc<ChatLink>,
        message: Option<String>,
    ) {
        let Ok(list) = self.store.active_deliveries(&acct.user_id).await else {
            return;
        };
        // A new attachment may have superseded the close event during the DB read.
        if !matches!(link.state(), LinkState::Stopped | LinkState::Unavailable) {
            return;
        }
        let entries = link.journal_entries();
        for d in list {
            if d.target_id != r.target_id
                || d.session_id != r.session_id
                || d.via == Some(DeliveryVia::Terminal)
                || !matches!(d.state, DeliveryState::Sent | DeliveryState::Running)
            {
                continue;
            }
            if let Some(turn) = delivery_turn(&d, &entries)
                && entries.iter().any(|e| matches!(&e.body, ChatEntryBody::Ended { turn: t, .. } if t == &turn))
            {
                self.adopt_delivery(acct, d, &entries, turn).await;
            } else {
                self.fail_delivery(
                    acct,
                    d,
                    message
                        .as_deref()
                        .unwrap_or("The session stopped before replying."),
                )
                .await;
            }
        }
    }

    async fn recover_deliveries(self: &Arc<Self>, acct: &Arc<AccountState>) {
        let Ok(list) = self.store.active_deliveries(&acct.user_id).await else {
            return;
        };
        for d in list {
            if d.state == DeliveryState::Pending {
                if d.prompt.is_some() {
                    self.dispatch(acct, d);
                } else if matches!(d.source, DeliverySource::Channel { .. }) {
                    self.deliver_channel(acct, d).await;
                } else {
                    self.fail_delivery(acct, d, "Outpost restarted before sending this message.")
                        .await;
                }
            } else if d.via == Some(DeliveryVia::Terminal) {
                self.terminal_work.notify_one();
            } else {
                let link = match self.link(&acct.owner(), &delivery_ref(&d)).await {
                    Ok(link) => link,
                    Err(error) => {
                        self.fail_delivery(acct, d, &error.message).await;
                        continue;
                    }
                };
                link.hold(&d.id);
                link.ensure(false);
                if link.state() == LinkState::Live {
                    self.reconcile_deliveries(acct, &delivery_ref(&d), &link, true).await;
                }
            }
        }
    }

    async fn retire_deliveries<F>(self: &Arc<Self>, acct: &Arc<AccountState>, pred: F, error: &str)
    where
        F: Fn(&Delivery) -> bool,
    {
        let Ok(list) = self.store.active_deliveries(&acct.user_id).await else {
            return;
        };
        for d in list {
            if not_stopped(&d) && pred(&d) {
                self.fail_delivery(acct, d, error).await;
            }
        }
    }

    // --------------------------------------------------------------------------------------------
    // Schedules
    // --------------------------------------------------------------------------------------------

    pub async fn save_schedule(
        self: &Arc<Self>,
        owner: &Owner,
        input: ScheduleInput,
    ) -> ServerResult<Schedule> {
        let acct = self.account(owner);
        self.save_schedule_inner(&acct, input, ScheduleCreator::User)
            .await
    }

    async fn save_schedule_inner(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        input: ScheduleInput,
        by: ScheduleCreator,
    ) -> ServerResult<Schedule> {
        let name = input.name.trim().to_owned();
        if name.is_empty() || name.chars().count() > 80 {
            return Err(ServerError::bad_request(
                "Name the schedule in one line of at most 80 characters.",
            ));
        }
        if input.prompt.trim().is_empty() || input.prompt.len() > CHAT_MAX_SCHEDULE_PROMPT {
            return Err(ServerError::bad_request(
                "The schedule message is empty or too long.",
            ));
        }
        let when = validate_schedule_when(&input.when, input.enabled)?;
        if by == ScheduleCreator::Session
            && let ScheduleWhen::Repeat { ref cron, ref time_zone } = when
        {
            let parsed = parse_cron(cron).map_err(ServerError::bad_request)?;
            let now = Timestamp::now();
            if let Some(gap) = shortest_gap_minutes(&parsed, time_zone, now, 32)
                .map_err(ServerError::bad_request)?
                && gap < CHAT_MIN_SESSION_SCHEDULE_MINUTES
            {
                let freq = if gap == 1 {
                    "every minute".to_owned()
                } else {
                    format!("{gap} minutes apart")
                };
                return Err(ServerError::bad_request(format!(
                    "A repeating schedule runs at most every {CHAT_MIN_SESSION_SCHEDULE_MINUTES} minutes; this one runs {freq}."
                )));
            }
        }

        self.fresh(acct).await?;
        let r = SessionRef {
            target_id: input.target_id.clone(),
            session_id: input.session_id.clone(),
        };
        if acct.find_session(&r).is_none() {
            return Err(ServerError::not_found("The session was not found."));
        }

        let (list, _) = self.store.list_schedules(&acct.user_id).await?;
        let existing = input
            .id
            .as_deref()
            .and_then(|id| list.iter().find(|s| s.id == id))
            .cloned();
        if input.id.is_some() && existing.is_none() {
            return Err(ServerError::not_found("Schedule not found."));
        }
        if existing.is_none() && list.len() >= CHAT_MAX_SCHEDULES {
            return Err(ServerError::conflict("Too many schedules."));
        }
        if existing.is_none() && by == ScheduleCreator::Session {
            let count = list
                .iter()
                .filter(|s| {
                    s.created_by == ScheduleCreator::Session
                        && s.target_id == input.target_id
                        && s.session_id == input.session_id
                })
                .count();
            if count >= CHAT_MAX_SESSION_SCHEDULES {
                return Err(ServerError::conflict(format!(
                    "This session already set up {CHAT_MAX_SESSION_SCHEDULES} schedules. Cancel one with cancel_schedule first."
                )));
            }
        }

        let edited = existing.is_some();
        let schedule = Schedule {
            id: existing
                .as_ref()
                .map(|s| s.id.clone())
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            name,
            target_id: input.target_id,
            session_id: input.session_id,
            prompt: input.prompt,
            when,
            enabled: input.enabled,
            created_at: existing
                .as_ref()
                .map(|s| s.created_at.clone())
                .unwrap_or_else(now_iso),
            created_by: existing.as_ref().map(|s| s.created_by).unwrap_or(by),
            last_run: existing.and_then(|s| s.last_run),
        };
        self.store
            .save_schedule(&acct.user_id, &schedule, None)
            .await?;
        acct.broadcast(ChatServerMessage::Schedule { schedule: schedule.clone() });

        let ((mid, mname), (sid, sname)) = acct.session_label(&SessionRef {
            target_id: schedule.target_id.clone(),
            session_id: schedule.session_id.clone(),
        });
        let mut log = LogInput::info(
            LogKind::Schedule,
            if edited { "edited" } else { "created" },
            format!(
                "Schedule {} was {}{}",
                schedule.name,
                if edited { "edited" } else { "created" },
                if by == ScheduleCreator::Session { " by its session" } else { "" }
            ),
        )
        .machine(mid, mname)
        .session(sid, sname)
        .detail("schedule", LogDetailValue::String(schedule.name.clone()))
        .detail("enabled", LogDetailValue::Bool(schedule.enabled))
        .detail(
            "createdBy",
            LogDetailValue::String(
                match schedule.created_by {
                    ScheduleCreator::User => "user",
                    ScheduleCreator::Session => "session",
                }
                .into(),
            ),
        );
        match &schedule.when {
            ScheduleWhen::Once { at } => {
                log = log.detail("at", LogDetailValue::String(at.clone()));
            }
            ScheduleWhen::Repeat { cron, time_zone } => {
                log = log
                    .detail("cron", LogDetailValue::String(cron.clone()))
                    .detail("timeZone", LogDetailValue::String(time_zone.clone()));
            }
        }
        self.activity.record(&acct.owner(), log);
        Ok(schedule)
    }

    pub async fn delete_schedule(&self, owner: &Owner, schedule_id: &str) -> ServerResult<()> {
        let acct = self.account(owner);
        self.remove_schedule_inner(&acct, schedule_id, ScheduleCreator::User)
            .await
    }

    async fn remove_schedule_inner(
        &self,
        acct: &AccountState,
        schedule_id: &str,
        by: ScheduleCreator,
    ) -> ServerResult<()> {
        let (list, _) = self.store.list_schedules(&acct.user_id).await?;
        let removed = list.into_iter().find(|s| s.id == schedule_id);
        self.store.delete_schedule(&acct.user_id, schedule_id).await?;
        acct.broadcast(ChatServerMessage::ScheduleRemoved {
            schedule_id: schedule_id.to_owned(),
        });
        if let Some(s) = removed {
            let ((mid, mname), (sid, sname)) = acct.session_label(&SessionRef {
                target_id: s.target_id.clone(),
                session_id: s.session_id.clone(),
            });
            self.activity.record(
                &acct.owner(),
                LogInput::info(
                    LogKind::Schedule,
                    "deleted",
                    format!(
                        "Schedule {} was deleted{}",
                        s.name,
                        if by == ScheduleCreator::Session { " by its session" } else { "" }
                    ),
                )
                .machine(mid, mname)
                .session(sid, sname)
                .detail("schedule", LogDetailValue::String(s.name)),
            );
        }
        Ok(())
    }

    pub async fn run_schedule(self: &Arc<Self>, owner: &Owner, schedule_id: &str) -> ServerResult<()> {
        let acct = self.account(owner);
        let (list, _) = self.store.list_schedules(&owner.user_id).await?;
        let Some(schedule) = list.into_iter().find(|s| s.id == schedule_id) else {
            return Err(ServerError::not_found("Schedule not found."));
        };
        self.fire_schedule(&acct, &schedule).await;
        Ok(())
    }

    async fn fire_schedule(self: &Arc<Self>, acct: &Arc<AccountState>, schedule: &Schedule) {
        let r = SessionRef {
            target_id: schedule.target_id.clone(),
            session_id: schedule.session_id.clone(),
        };
        let ((mid, mname), (sid, sname)) = acct.session_label(&r);
        self.activity.record(
            &acct.owner(),
            LogInput::info(
                LogKind::Schedule,
                "fired",
                format!("Schedule {} ran", schedule.name),
            )
            .machine(mid, mname)
            .session(sid, sname)
            .detail("schedule", LogDetailValue::String(schedule.name.clone())),
        );
        let delivery = new_delivery(
            &r,
            DeliverySource::Schedule { schedule_id: schedule.id.clone() },
            Some(schedule_prompt(schedule)),
            Some(ChatOrigin::Schedule {
                schedule_id: schedule.id.clone(),
                name: schedule.name.clone(),
            }),
        );
        if self.add_delivery(acct, &delivery).await.is_ok() {
            self.dispatch(acct, delivery);
        }
    }

    async fn schedule_ran(
        &self,
        acct: &AccountState,
        schedule_id: &str,
        ok: bool,
        message: Option<String>,
    ) {
        let Ok((list, _)) = self.store.list_schedules(&acct.user_id).await else {
            return;
        };
        let Some(mut found) = list.into_iter().find(|s| s.id == schedule_id) else {
            return;
        };
        if ok && schedule_is_due(&found, Timestamp::now()) {
            let _ = self.store.delete_schedule(&acct.user_id, schedule_id).await;
            acct.broadcast(ChatServerMessage::ScheduleRemoved {
                schedule_id: schedule_id.to_owned(),
            });
        } else {
            found.last_run = Some(ScheduleLastRun { at: now_iso(), ok, message });
            let _ = self.store.save_schedule(&acct.user_id, &found, None).await;
            acct.broadcast(ChatServerMessage::Schedule { schedule: found });
        }
    }

    async fn tick_schedules(self: &Arc<Self>) {
        if self.cancel.is_cancelled() {
            return;
        }
        if self
            .schedule_ticking
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let now = Timestamp::now();
        let accts: Vec<Arc<AccountState>> =
            self.accounts.iter().map(|e| e.value().clone()).collect();
        for acct in accts {
            if self.deployment.account(&acct.user_id).is_none() {
                self.evict_account(&acct.user_id);
                continue;
            }
            let Ok((list, fired)) = self.store.list_schedules(&acct.user_id).await else {
                continue;
            };
            for mut sched in list {
                if !sched.enabled {
                    continue;
                }
                match &sched.when {
                    ScheduleWhen::Once { .. } => {
                        if !schedule_is_due(&sched, now) {
                            continue;
                        }
                        sched.enabled = false;
                        if self.store.save_schedule(&acct.user_id, &sched, None).await.is_ok() {
                            acct.broadcast(ChatServerMessage::Schedule { schedule: sched.clone() });
                            self.fire_schedule(&acct, &sched).await;
                        }
                    }
                    ScheduleWhen::Repeat { cron, time_zone } => {
                        let Ok(parsed) = parse_cron(cron) else { continue };
                        let Ok(tz) = TimeZone::get(time_zone) else { continue };
                        if !cron_matches(&parsed, now, &tz) {
                            continue;
                        }
                        let slot = schedule_slot_key(now, &tz);
                        if fired.get(&sched.id).map(String::as_str) == Some(slot.as_str()) {
                            continue;
                        }
                        if self
                            .store
                            .set_schedule_fired_slot(&acct.user_id, &sched.id, &slot)
                            .await
                            .is_ok()
                        {
                            self.fire_schedule(&acct, &sched).await;
                        }
                    }
                }
            }
        }
        self.schedule_ticking.store(false, Ordering::SeqCst);
    }

    // --------------------------------------------------------------------------------------------
    // Agent MCP Tools (all 10 workspace/chat orchestration tools)
    // --------------------------------------------------------------------------------------------

    fn allow_rate(&self, map: &Mutex<HashMap<String, Vec<i64>>>, r: &SessionRef, window_ms: i64, max: usize, record: bool) -> bool {
        let mut g = map.lock();
        let now = now_ms();
        let cutoff = now - window_ms;
        g.retain(|_, times| {
            times.retain(|&t| t > cutoff);
            !times.is_empty()
        });
        let key = r.key();
        let entry = g.entry(key).or_default();
        if entry.len() >= max {
            return false;
        }
        if record {
            entry.push(now);
        }
        true
    }

    async fn running_origin(&self, acct: &AccountState, r: &SessionRef) -> Option<ChatOrigin> {
        if let Some(link) = self.links.get(&link_key(&acct.user_id, r)) {
            let entries = link.journal_entries();
            let ended: HashSet<&str> = entries
                .iter()
                .filter_map(|e| match &e.body {
                    ChatEntryBody::Ended { turn, .. } => Some(turn.as_str()),
                    _ => None,
                })
                .collect();
            if let Some(started_turn) = entries.iter().rev().find_map(|e| match &e.body {
                ChatEntryBody::Started { turn } if !ended.contains(turn.as_str()) => {
                    Some(turn.as_str())
                }
                _ => None,
            }) && let Some(origin) = entries.iter().find_map(|e| match &e.body {
                ChatEntryBody::Queued { turn, origin, .. } if turn == started_turn => {
                    Some(origin.clone())
                }
                _ => None,
            }) {
                return Some(origin);
            }
        }
        let list = self.store.active_deliveries(&acct.user_id).await.ok()?;
        list.into_iter()
            .find(|d| {
                d.via == Some(DeliveryVia::Terminal)
                    && d.state == DeliveryState::Running
                    && delivery_ref(d).key() == r.key()
            })
            .and_then(|d| d.origin)
    }

    async fn next_thread(&self, acct: &AccountState, r: &SessionRef) -> Result<(String, u32), String> {
        let origin = self.running_origin(acct, r).await;
        let thread_id = match origin {
            Some(ChatOrigin::Session { thread_id, .. })
            | Some(ChatOrigin::Reply { thread_id, .. }) => thread_id,
            _ => Uuid::new_v4().to_string(),
        };
        let hop = self
            .store
            .bump_thread_hop(&acct.user_id, &thread_id, CHAT_THREAD_HOPS)
            .await
            .map_err(|e| e.message)?
            .ok_or_else(|| {
                "This conversation between sessions reached its limit. Report back to the user instead.".to_owned()
            })?;
        Ok((thread_id, hop))
    }

    fn resolve_named_session(&self, acct: &AccountState, wanted: Option<&str>) -> Result<ChatSession, String> {
        let raw = wanted.map(str::trim).filter(|s| !s.is_empty()).ok_or("Name a session.")?;
        let key = raw.trim_start_matches('@').to_ascii_lowercase();
        let g = acct.inner.lock();
        let matches: Vec<ChatSession> = g
            .view
            .iter()
            .filter(|s| s.handle == key || s.session.name.to_ascii_lowercase() == key)
            .cloned()
            .collect();
        if matches.is_empty() {
            return Err(format!("No session named {raw}. Call list_sessions to see the names."));
        }
        if matches.len() > 1 {
            let handles = matches
                .iter()
                .map(|s| format!("@{}", s.handle))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!("Several sessions are named {raw}; use one of: {handles}."));
        }
        Ok(matches.into_iter().next().unwrap())
    }

    fn resolve_named_machine(&self, acct: &AccountState, wanted: Option<&str>) -> Result<String, String> {
        let raw = wanted.map(str::trim).filter(|s| !s.is_empty()).ok_or("Name a machine.")?;
        let key = raw.to_ascii_lowercase();
        let g = acct.inner.lock();
        let matches: Vec<&ChatTarget> = g
            .targets
            .iter()
            .filter(|t| t.id == raw || t.name.to_ascii_lowercase() == key)
            .collect();
        if matches.len() != 1 {
            return Err(if matches.len() > 1 {
                format!("Several machines are named {raw}. Use a machine ID.")
            } else {
                format!("No machine named {raw}. Call list_machines to see them.")
            });
        }
        if let Some(ref err) = matches[0].error {
            return Err(format!("{} is not reachable: {err}", matches[0].name));
        }
        Ok(matches[0].id.clone())
    }

    async fn view_session_link(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        session: &ChatSession,
    ) -> Result<Option<Arc<ChatLink>>, String> {
        let r = SessionRef {
            target_id: session.target_id.clone(),
            session_id: session.session.id.clone(),
        };
        let link = self
            .link(&acct.owner(), &r)
            .await
            .map_err(|e| e.message)?;
        let _subscription = link.subscribe();
        link.ensure(false);
        match link.wait_live(Duration::from_secs(20)).await {
            Ok(_) => Ok(Some(link)),
            Err(_) if link.state() == LinkState::Stopped => Ok(None),
            Err(error) => Err(format!("@{}: {error}", session.handle)),
        }
    }

    pub async fn call_agent_tool(
        self: &Arc<Self>,
        owner: &Owner,
        caller_ref: Option<&SessionRef>,
        tool: &str,
        args: Value,
    ) -> Result<Value, String> {
        let acct = self.account(owner);
        self.fresh(&acct).await.map_err(|e| e.message)?;
        let obj = args.as_object().cloned().unwrap_or_default();

        match tool {
            "list_machines" => {
                let g = acct.inner.lock();
                let machines: Vec<Value> = g
                    .targets
                    .iter()
                    .map(|t| {
                        let count = g.view.iter().filter(|s| s.target_id == t.id).count();
                        let mut m = serde_json::Map::new();
                        m.insert("machine".into(), Value::String(t.name.clone()));
                        m.insert("sessions".into(), json!(count));
                        m.insert("reachable".into(), Value::Bool(t.error.is_none()));
                        if let Some(ref p) = t.error {
                            m.insert("problem".into(), Value::String(p.clone()));
                        }
                        Value::Object(m)
                    })
                    .collect();
                return Ok(json!({ "machines": machines }));
            }
            "list_sessions" => {
                let sessions_out: Vec<Value> = {
                    let g = acct.inner.lock();
                    g.view
                        .iter()
                        .filter(|s| match caller_ref {
                            Some(c) => s.target_id != c.target_id || s.session.id != c.session_id,
                            None => true,
                        })
                        .map(|s| {
                            json!({
                                "handle": format!("@{}", s.handle),
                                "id": s.session.id,
                                "name": s.session.name,
                                "tool": s.session.tool,
                                "machine": s.target,
                                "directory": s.session.root_dir,
                                "activity": s.session.activity.state,
                                "runningIn": s.session.driver,
                            })
                        })
                        .collect()
                };
                let channels: Vec<String> = if let Some(c) = caller_ref {
                    self.store
                        .list_channels(&acct.user_id)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|ch| {
                            ch.members.iter().any(|m| {
                                m.target_id == c.target_id && m.session_id == c.session_id
                            })
                        })
                        .map(|ch| format!("#{}", ch.name))
                        .collect()
                } else {
                    Vec::new()
                };
                return Ok(json!({ "sessions": sessions_out, "channels": channels }));
            }
            _ => {}
        }

        let Some(caller_ref) = caller_ref else {
            return Err("This tool requires a managed Outpost session.".into());
        };
        let sender = acct.find_session(caller_ref);

        match tool {
            "message_session" => {
                let message = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Write a message.")?;
                if message.len() > CHAT_MAX_TEXT {
                    return Err("The message is too long.".into());
                }
                let recipient = self.resolve_named_session(
                    &acct,
                    obj.get("session").and_then(Value::as_str),
                )?;
                if recipient.target_id == caller_ref.target_id
                    && recipient.session.id == caller_ref.session_id
                {
                    return Err("That is this session.".into());
                }
                if !self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, true) {
                    return Err("Too many messages this minute. Wait, or report back to the user.".into());
                }
                let (thread_id, hop) = self.next_thread(&acct, caller_ref).await?;
                self.send_session_message(
                    &acct,
                    caller_ref,
                    sender.as_ref(),
                    &SessionRef {
                        target_id: recipient.target_id.clone(),
                        session_id: recipient.session.id.clone(),
                    },
                    thread_id,
                    hop,
                    message,
                )
                .await
                .map_err(|e| e.message)?;
                let via_terminal = recipient.session.driver == Some(DriverKind::Terminal)
                    || (recipient.session.driver.is_none()
                        && recipient.session.tool.supports_terminal());
                let note = if via_terminal && recipient.session.delivery == DeliveryMode::Manual {
                    "That session takes messages when its user delivers them. The reply arrives here as a new message."
                } else {
                    "The reply arrives here later as a new message."
                };
                Ok(json!({
                    "sent": true,
                    "to": format!("@{}", recipient.handle),
                    "note": note,
                }))
            }
            "read_session" => {
                let count = match obj.get("turns") {
                    None => 3usize,
                    Some(v) => {
                        let n = v.as_u64().ok_or("turns is a whole number from 1 to 10.")?;
                        if !(1..=10).contains(&n) {
                            return Err("turns is a whole number from 1 to 10.".into());
                        }
                        n as usize
                    }
                };
                let session = self.resolve_named_session(
                    &acct,
                    obj.get("session").and_then(Value::as_str),
                )?;
                let mut out = serde_json::Map::new();
                out.insert("session".into(), Value::String(format!("@{}", session.handle)));
                out.insert("id".into(), Value::String(session.session.id.clone()));
                out.insert("name".into(), Value::String(session.session.name.clone()));
                out.insert("tool".into(), json!(session.session.tool));
                out.insert("machine".into(), Value::String(session.target.clone()));
                out.insert("directory".into(), Value::String(session.session.root_dir.clone()));

                let Some(link) = self.view_session_link(&acct, &session).await? else {
                    out.insert("running".into(), Value::Bool(false));
                    out.insert(
                        "note".into(),
                        Value::String(format!(
                            "@{} is stopped. Its earlier conversations are in search_history and read_context with sessionId {}.",
                            session.handle, session.session.id
                        )),
                    );
                    return Ok(Value::Object(out));
                };
                let entries = link.journal_entries();
                let act = link
                    .info()
                    .map(|i| i.activity.state)
                    .unwrap_or(session.session.activity.state);
                let dig = digest_journal(&entries, count);
                out.insert("running".into(), Value::Bool(true));
                out.insert("activity".into(), json!(act));
                out.insert("runningIn".into(), json!(session.session.driver));
                if let Some(dmap) = dig.as_object() {
                    for (k, v) in dmap {
                        out.insert(k.clone(), v.clone());
                    }
                }
                Ok(Value::Object(out))
            }
            "start_session" => {
                let message = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Write the first message.")?;
                if message.len() > CHAT_MAX_TEXT {
                    return Err("The message is too long.".into());
                }
                let target_id = match obj.get("machine").and_then(Value::as_str) {
                    None => caller_ref.target_id.clone(),
                    Some(m) => self.resolve_named_machine(&acct, Some(m))?,
                };
                let harness: HarnessId = match obj.get("tool") {
                    Some(v) => serde_json::from_value(v.clone()).map_err(|_| {
                        format!(
                            "tool is one of {}.",
                            HarnessId::ALL
                                .iter()
                                .map(|h| h.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })?,
                    None => sender
                        .as_ref()
                        .map(|s| s.session.tool)
                        .ok_or("Specify tool.")?,
                };
                let root_dir = match obj.get("directory").and_then(Value::as_str) {
                    Some(d) => d.to_owned(),
                    None if target_id == caller_ref.target_id => sender
                        .as_ref()
                        .map(|s| s.session.root_dir.clone())
                        .ok_or("Give the directory on that machine.")?,
                    None => return Err("Give the directory on that machine.".into()),
                };
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("Name the session.")?
                    .to_owned();
                let mut input = SessionInput {
                    name,
                    root_dir,
                    tool: harness,
                    create_directory: obj.get("create_directory").and_then(Value::as_bool),
                    instructions: obj
                        .get("instructions")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                    model: None,
                    context_window: None,
                    reasoning_effort: None,
                    mode: None,
                    mcp_servers: None,
                    args: None,
                    env: None,
                    proxy: None,
                    provider: None,
                    fork: None,
                };
                if input.create_directory != Some(true) {
                    input.create_directory = None;
                }
                input
                    .validate()
                    .map_err(|e| format!("The session settings are not valid: {}", e.message))?;

                if !self.allow_rate(
                    &self.starts_rate,
                    caller_ref,
                    3_600_000,
                    CHAT_SESSION_STARTS_PER_HOUR,
                    false,
                ) {
                    return Err(format!(
                        "This session started {CHAT_SESSION_STARTS_PER_HOUR} sessions in the last hour. Message an existing one instead."
                    ));
                }
                if !self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, true) {
                    return Err("Too many messages this minute. Wait, or report back to the user.".into());
                }
                let (thread_id, hop) = self.next_thread(&acct, caller_ref).await?;
                let ctx = resolve_target(
                    &self.deployment,
                    &self.machines,
                    self.multiplex_dir.clone(),
                    owner,
                    &target_id,
                )
                .await
                .map_err(|e| e.message)?;
                let created = self
                    .sessions_client
                    .create(&ctx, &input, None)
                    .await
                    .map_err(|e| e.message)?;
                let by = sender
                    .as_ref()
                    .map(|s| format!("@{}", s.handle))
                    .unwrap_or_else(|| "a session".into());
                log_session_created(&self.activity, &ctx, &created, None, None, Some(&by));
                self.allow_rate(
                    &self.starts_rate,
                    caller_ref,
                    3_600_000,
                    CHAT_SESSION_STARTS_PER_HOUR,
                    true,
                );
                let _ = self.refresh(&acct).await;
                let created_ref = SessionRef {
                    target_id: target_id.clone(),
                    session_id: created.id.clone(),
                };
                let created_view = acct.find_session(&created_ref);
                self.send_session_message(
                    &acct,
                    caller_ref,
                    sender.as_ref(),
                    &created_ref,
                    thread_id,
                    hop,
                    message,
                )
                .await
                .map_err(|e| e.message)?;
                let note = if created.tool.supports_terminal() {
                    "It works on the message in its own terminal, and its reply arrives here later as a new message. Follow it with read_session; the user sees it with their other sessions."
                } else {
                    "It works on the message in its own chat, and its reply arrives here later as a new message. Follow it with read_session; the user sees it with their other sessions."
                };
                Ok(json!({
                    "started": true,
                    "session": created_view.as_ref().map(|s| format!("@{}", s.handle)).unwrap_or_else(|| created.name.clone()),
                    "id": created.id,
                    "name": created.name,
                    "tool": created.tool,
                    "machine": acct.machine_name(&target_id),
                    "directory": created.root_dir,
                    "note": note,
                }))
            }
            "post_to_channel" => {
                let message = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Write a message.")?;
                if message.len() > CHAT_MAX_TEXT {
                    return Err("The message is too long.".into());
                }
                let raw_name = obj
                    .get("channel")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches('#')
                    .to_ascii_lowercase();
                let channels = self
                    .store
                    .list_channels(&acct.user_id)
                    .await
                    .map_err(|e| e.message)?;
                let channel = channels.into_iter().find(|ch| {
                    ch.name.to_ascii_lowercase() == raw_name
                        && ch.members.iter().any(|m| {
                            m.target_id == caller_ref.target_id
                                && m.session_id == caller_ref.session_id
                        })
                });
                let Some(channel) = channel else {
                    return Err(format!(
                        "This session is not in #{}. list_sessions shows its channels.",
                        if raw_name.is_empty() { "?" } else { &raw_name }
                    ));
                };
                let member = channel
                    .members
                    .iter()
                    .find(|m| {
                        m.target_id == caller_ref.target_id
                            && m.session_id == caller_ref.session_id
                    })
                    .cloned()
                    .unwrap();
                if !self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, true) {
                    return Err("Too many messages this minute. Wait, or report back to the user.".into());
                }
                let origin = self.running_origin(&acct, caller_ref).await;
                let running_source = self
                    .store
                    .active_deliveries(&acct.user_id)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .find(|d| {
                        not_stopped(d)
                            && matches!(&d.source, DeliverySource::Channel { channel_id, .. } if channel_id == &channel.id)
                            && delivery_ref(d).key() == caller_ref.key()
                    })
                    .and_then(|d| match d.source {
                        DeliverySource::Channel { root, hop, .. } => Some((root, hop)),
                        _ => None,
                    });
                let id = Uuid::new_v4().to_string();
                let known: Vec<String> = channel.members.iter().map(|m| m.handle.clone()).collect();
                let found = parse_mentions(message, &known);
                let mentions = if found.everyone { known } else { found.handles };
                let (root, hop) = match running_source {
                    Some((r, h)) => (r, h + 1),
                    None => (id.clone(), if origin.is_some() { 1 } else { 0 }),
                };
                let msg = ChannelMessage {
                    id,
                    channel_id: channel.id.clone(),
                    at: now_iso(),
                    author: MessageAuthor::Session {
                        target_id: member.target_id.clone(),
                        session_id: member.session_id.clone(),
                        name: member.name.clone(),
                        handle: member.handle.clone(),
                    },
                    text: message.trim().to_owned(),
                    mentions,
                    root,
                    hop,
                    turn: None,
                    key: None,
                    files: Vec::new(),
                };
                self.store
                    .append_message_dedup(&msg)
                    .await
                    .map_err(|e| e.message)?;
                acct.broadcast(ChatServerMessage::Message { message: msg.clone() });
                self.route_channel_message(&acct, &channel, &msg, Some(caller_ref))
                    .await;
                Ok(json!({ "posted": true, "channel": format!("#{}", channel.name) }))
            }
            "fetch_file" => {
                let src_sess = self.resolve_named_session(
                    &acct,
                    obj.get("session").and_then(Value::as_str),
                )?;
                let wanted = obj
                    .get("file")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("Name the file or give its ID.")?;
                let src_ctx = resolve_target(
                    &self.deployment,
                    &self.machines,
                    self.multiplex_dir.clone(),
                    owner,
                    &src_sess.target_id,
                )
                .await
                .map_err(|e| e.message)?;
                let files = self
                    .files_client
                    .list(&src_ctx, &src_sess.session.id, None)
                    .await
                    .map_err(|e| e.message)?;
                let file = files
                    .iter()
                    .find(|f| f.id == wanted)
                    .or_else(|| files.iter().rev().find(|f| f.name == wanted))
                    .cloned();
                let Some(file) = file else {
                    let names = files
                        .iter()
                        .map(|f| f.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(format!(
                        "@{} has no file {wanted}. Its files: {}.",
                        src_sess.handle,
                        if names.is_empty() { "none" } else { &names }
                    ));
                };
                let (meta, stream) = self
                    .files_client
                    .open_read_stream(&src_ctx, &src_sess.session.id, &file.id, None)
                    .await
                    .map_err(|e| e.message)?;
                let dest_ctx = resolve_target(
                    &self.deployment,
                    &self.machines,
                    self.multiplex_dir.clone(),
                    owner,
                    &caller_ref.target_id,
                )
                .await
                .map_err(|e| e.message)?;
                let stored = self
                    .files_client
                    .receive_stream(
                        &dest_ctx,
                        &caller_ref.session_id,
                        &file.name,
                        meta.size,
                        stream,
                        None,
                    )
                    .await
                    .map_err(|e| e.message)?;
                Ok(json!({
                    "stored": true,
                    "file": stored,
                    "from": format!("@{}", src_sess.handle),
                }))
            }
            "schedule_task" => {
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.chars().count() <= 80)
                    .ok_or("Name the schedule in one line of at most 80 characters.")?
                    .to_owned();
                let message = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Write the message to send.")?
                    .to_owned();
                if message.len() > CHAT_MAX_SCHEDULE_PROMPT {
                    return Err("The message is too long.".into());
                }
                let when = parse_agent_schedule_when(&obj)?;
                if !self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, true) {
                    return Err("Too many messages this minute. Wait, or report back to the user.".into());
                }
                let sched = self
                    .save_schedule_inner(
                        &acct,
                        ScheduleInput {
                            id: None,
                            name,
                            target_id: caller_ref.target_id.clone(),
                            session_id: caller_ref.session_id.clone(),
                            prompt: message,
                            when,
                            enabled: true,
                        },
                        ScheduleCreator::Session,
                    )
                    .await
                    .map_err(|e| e.message)?;
                let mut out = schedule_agent_view(&sched);
                if let Some(m) = out.as_object_mut() {
                    m.insert("scheduled".into(), Value::Bool(true));
                    m.insert("now".into(), Value::String(now_iso()));
                    m.insert(
                        "note".into(),
                        Value::String(
                            "Outpost sends the message to this session then, as a new turn. The user sees it under Schedules in Chat.".into(),
                        ),
                    );
                }
                Ok(out)
            }
            "list_schedules" => {
                let (list, _) = self
                    .store
                    .list_schedules(&acct.user_id)
                    .await
                    .map_err(|e| e.message)?;
                let mine: Vec<Value> = list
                    .iter()
                    .filter(|s| {
                        s.target_id == caller_ref.target_id && s.session_id == caller_ref.session_id
                    })
                    .map(schedule_agent_view)
                    .collect();
                Ok(json!({ "now": now_iso(), "schedules": mine }))
            }
            "cancel_schedule" => {
                let wanted = obj
                    .get("schedule")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("Name the schedule or give its ID.")?;
                let (list, _) = self
                    .store
                    .list_schedules(&acct.user_id)
                    .await
                    .map_err(|e| e.message)?;
                let mine: Vec<Schedule> = list
                    .into_iter()
                    .filter(|s| {
                        s.target_id == caller_ref.target_id && s.session_id == caller_ref.session_id
                    })
                    .collect();
                let named: Vec<&Schedule> = mine
                    .iter()
                    .filter(|s| s.name.eq_ignore_ascii_case(wanted))
                    .collect();
                let found = mine
                    .iter()
                    .find(|s| s.id == wanted)
                    .or_else(|| if named.len() == 1 { Some(named[0]) } else { None })
                    .cloned();
                let Some(found) = found else {
                    return Err(if !named.is_empty() {
                        format!("Several schedules are named {wanted}; use an ID from list_schedules.")
                    } else {
                        format!("This session has no schedule {wanted}. list_schedules shows them.")
                    });
                };
                if found.created_by != ScheduleCreator::Session {
                    return Err(format!(
                        "The user set up {}. Ask them to change it in Chat.",
                        found.name
                    ));
                }
                self.remove_schedule_inner(&acct, &found.id, ScheduleCreator::Session)
                    .await
                    .map_err(|e| e.message)?;
                Ok(json!({ "cancelled": true, "id": found.id, "name": found.name }))
            }
            "alert_user" => {
                let raw_style = obj
                    .get("style")
                    .and_then(Value::as_str)
                    .ok_or("Specify style: incident, approval, warning, or spotlight.")?;
                let style = UrgentAlertStyle::parse(raw_style)
                    .ok_or("style must be one of: incident, approval, warning, spotlight.")?;
                let title: String = obj
                    .get("title")
                    .and_then(Value::as_str)
                    .map(|s| {
                        s.chars()
                            .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
                            .filter(|c| !c.is_control())
                            .collect::<String>()
                    })
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .ok_or("Give a short title for the alert.")?;
                if title.chars().count() > MAX_URGENT_ALERT_TITLE_CHARS {
                    return Err(format!(
                        "Alert title must be at most {MAX_URGENT_ALERT_TITLE_CHARS} characters."
                    ));
                }
                let message: String = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(|s| {
                        s.chars()
                            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                            .collect::<String>()
                    })
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .ok_or("Give a message explaining what needs immediate attention.")?;
                if message.chars().count() > MAX_URGENT_ALERT_MESSAGE_CHARS {
                    return Err(format!(
                        "Alert message must be at most {MAX_URGENT_ALERT_MESSAGE_CHARS} characters."
                    ));
                }
                let url = match obj.get("url") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(raw)) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            None
                        } else if !outpost_protocol::validate::is_valid_http_url(
                            trimmed,
                            MAX_URGENT_ALERT_URL_BYTES,
                        ) {
                            return Err("url must be a valid http:// or https:// URL.".into());
                        } else {
                            Some(trimmed.to_owned())
                        }
                    }
                    Some(_) => return Err("url must be an http:// or https:// string.".into()),
                };
                let action_label = match obj.get("action_label") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(raw)) => {
                        let cleaned: String = raw
                            .chars()
                            .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
                            .filter(|c| !c.is_control())
                            .collect();
                        let trimmed = cleaned.trim();
                        if trimmed.is_empty() {
                            None
                        } else if trimmed.chars().count() > MAX_URGENT_ALERT_ACTION_LABEL_CHARS {
                            return Err(format!(
                                "action_label must be at most {MAX_URGENT_ALERT_ACTION_LABEL_CHARS} characters."
                            ));
                        } else {
                            Some(trimmed.to_owned())
                        }
                    }
                    Some(_) => return Err("action_label must be a string.".into()),
                };
                let badge = match obj.get("badge") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(raw)) => {
                        let cleaned: String = raw
                            .chars()
                            .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
                            .filter(|c| !c.is_control())
                            .collect();
                        let trimmed = cleaned.trim();
                        if trimmed.is_empty() {
                            None
                        } else if trimmed.chars().count() > MAX_URGENT_ALERT_BADGE_CHARS {
                            return Err(format!(
                                "badge must be at most {MAX_URGENT_ALERT_BADGE_CHARS} characters."
                            ));
                        } else {
                            Some(trimmed.to_owned())
                        }
                    }
                    Some(_) => return Err("badge must be a string.".into()),
                };
                if !self.allow_rate(&self.alerts_rate, caller_ref, 600_000, 4, true) {
                    return Err(
                        "Rate limit reached: at most 4 urgent alerts per 10 minutes per session."
                            .into(),
                    );
                }
                let (target_name, session_name) = {
                    let g = acct.inner.lock();
                    let tname = g
                        .targets
                        .iter()
                        .find(|t| t.id == caller_ref.target_id)
                        .map(|t| t.name.clone())
                        .or_else(|| sender.as_ref().map(|s| s.target.clone()))
                        .unwrap_or_else(|| caller_ref.target_id.clone());
                    let sname = sender
                        .as_ref()
                        .map(|s| s.session.name.clone())
                        .unwrap_or_else(|| caller_ref.session_id.clone());
                    (tname, sname)
                };
                let level = match style {
                    UrgentAlertStyle::Incident => LogLevel::Error,
                    UrgentAlertStyle::Approval | UrgentAlertStyle::Warning => LogLevel::Warning,
                    UrgentAlertStyle::Spotlight => LogLevel::Info,
                };
                let mut input = LogInput::info(
                    LogKind::Agent,
                    "alert",
                    format!("[{}] {title}: {message}", style.label()),
                )
                .level(level)
                .machine(caller_ref.target_id.clone(), target_name)
                .session(caller_ref.session_id.clone(), session_name)
                .detail("style", LogDetailValue::String(style.as_str().to_owned()))
                .detail("title", LogDetailValue::String(title.clone()))
                .detail("message", LogDetailValue::String(message.clone()));
                if let Some(ref b) = badge {
                    input = input.detail("badge", LogDetailValue::String(b.clone()));
                }
                if let Some(ref u) = url {
                    input = input.detail("url", LogDetailValue::String(u.clone()));
                    if let Some(ref lbl) = action_label {
                        input = input.detail("actionLabel", LogDetailValue::String(lbl.clone()));
                    }
                }
                let ev = self
                    .activity
                    .record_sync(&acct.owner(), input)
                    .await
                    .map_err(|e| e.message)?;
                Ok(json!({
                    "alerted": true,
                    "id": ev.id,
                    "style": style.as_str(),
                    "title": title,
                    "at": ev.time,
                }))
            }
            _ => Err("Unknown Outpost tool.".into()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_session_message(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        caller_ref: &SessionRef,
        sender: Option<&ChatSession>,
        recipient: &SessionRef,
        thread_id: String,
        hop: u32,
        text: &str,
    ) -> ServerResult<()> {
        let from_name = sender
            .map(|s| s.session.name.clone())
            .unwrap_or_else(|| "session".into());
        let from_handle = sender
            .map(|s| s.handle.clone())
            .unwrap_or_else(|| "session".into());
        let delivery = new_delivery(
            recipient,
            DeliverySource::Session {
                thread_id: thread_id.clone(),
                hop,
                from: ChannelMember {
                    target_id: caller_ref.target_id.clone(),
                    session_id: caller_ref.session_id.clone(),
                    name: from_name.clone(),
                    handle: from_handle.clone(),
                },
                reply: false,
            },
            Some(session_prompt(&from_handle, text)),
            Some(ChatOrigin::Session {
                from: OriginPeer {
                    target_id: caller_ref.target_id.clone(),
                    session_id: caller_ref.session_id.clone(),
                    name: from_name,
                },
                thread_id,
                summary: summary(text),
            }),
        );
        self.add_delivery(acct, &delivery).await?;
        self.dispatch(acct, delivery);
        Ok(())
    }
}

fn new_delivery(
    r: &SessionRef,
    source: DeliverySource,
    prompt: Option<String>,
    origin: Option<ChatOrigin>,
) -> Delivery {
    let at = now_iso();
    Delivery {
        target_id: r.target_id.clone(),
        session_id: r.session_id.clone(),
        id: Uuid::new_v4().to_string(),
        state: DeliveryState::Pending,
        turn: None,
        source,
        rerun: None,
        prompt,
        files: Vec::new(),
        host: None,
        via: None,
        origin,
        error: None,
        created_at: at.clone(),
        updated_at: at,
    }
}

fn delivery_turn(d: &Delivery, entries: &[ChatEntry]) -> Option<String> {
    d.turn.clone().or_else(|| {
        let key = prompt_key(d);
        entries.iter().find_map(|e| match &e.body {
            ChatEntryBody::Queued { turn, key: Some(k), .. } if k == &key => Some(turn.clone()),
            _ => None,
        })
    })
}

fn entry_turn(body: &ChatEntryBody) -> Option<&str> {
    match body {
        ChatEntryBody::Queued { turn, .. }
        | ChatEntryBody::Unqueued { turn }
        | ChatEntryBody::Started { turn }
        | ChatEntryBody::Ended { turn, .. }
        | ChatEntryBody::Permission { turn, .. }
        | ChatEntryBody::Resolved { turn, .. } => Some(turn.as_str()),
        ChatEntryBody::Update { turn, .. }
        | ChatEntryBody::Notice { turn, .. }
        | ChatEntryBody::File { turn, .. } => turn.as_deref(),
        ChatEntryBody::History { .. } => None,
    }
}

fn validate_channel_name(raw: &str) -> ServerResult<String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty()
        || clean.len() > 48
        || !clean
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(ServerError::bad_request(
            "Channel names use lowercase letters, numbers, hyphens, or underscores (1-48 chars).",
        ));
    }
    Ok(clean)
}

fn resolve_new_members(
    acct: &AccountState,
    retained: &[ChannelMember],
    additions: &[SessionRef],
) -> ServerResult<Vec<ChannelMember>> {
    let mut seen: HashSet<String> = retained
        .iter()
        .map(|m| format!("{}/{}", m.target_id, m.session_id))
        .collect();
    let mut used_handles: HashSet<String> = retained.iter().map(|m| m.handle.clone()).collect();
    let mut deduped = Vec::new();
    for r in additions {
        if seen.insert(r.key()) {
            deduped.push(r.clone());
        }
    }
    if retained.len() + deduped.len() > CHAT_MAX_MEMBERS {
        return Err(ServerError::conflict(format!(
            "A channel can have up to {CHAT_MAX_MEMBERS} members."
        )));
    }
    let mut added = Vec::with_capacity(deduped.len());
    for r in deduped {
        let Some(sess) = acct.find_session(&r) else {
            return Err(ServerError::not_found(
                "This session is no longer available to add.",
            ));
        };
        let mut handle = sess.handle.clone();
        let mut suffix = 2usize;
        while used_handles.contains(&handle) {
            let ending = format!("-{suffix}");
            let base: String = sess
                .handle
                .chars()
                .take(48usize.saturating_sub(ending.len()))
                .collect();
            handle = format!("{base}{ending}");
            suffix += 1;
        }
        used_handles.insert(handle.clone());
        added.push(ChannelMember {
            target_id: r.target_id,
            session_id: r.session_id,
            name: sess.session.name,
            handle,
        });
    }
    Ok(added)
}

fn validate_schedule_when(when: &ScheduleWhen, enabled: bool) -> ServerResult<ScheduleWhen> {
    match when {
        ScheduleWhen::Repeat { cron, time_zone } => {
            parse_cron(cron).map_err(ServerError::bad_request)?;
            if !valid_time_zone(time_zone) {
                return Err(ServerError::bad_request("Unknown time zone."));
            }
            Ok(when.clone())
        }
        ScheduleWhen::Once { at } => {
            let ts: Timestamp = at
                .parse()
                .map_err(|_| ServerError::bad_request("Invalid time."))?;
            let at_ms = ts.as_millisecond();
            let now = now_ms();
            if enabled && at_ms <= now {
                return Err(ServerError::bad_request("Choose a time in the future."));
            }
            if at_ms - now > YEAR_MS {
                return Err(ServerError::bad_request("Choose a time within a year."));
            }
            Ok(ScheduleWhen::Once { at: ts.to_string() })
        }
    }
}

fn schedule_is_due(schedule: &Schedule, now: Timestamp) -> bool {
    match &schedule.when {
        ScheduleWhen::Once { at } => at
            .parse::<Timestamp>()
            .is_ok_and(|ts| ts.as_millisecond() <= now.as_millisecond()),
        ScheduleWhen::Repeat { .. } => false,
    }
}

fn parse_agent_schedule_when(obj: &serde_json::Map<String, Value>) -> Result<ScheduleWhen, String> {
    let mut given = Vec::new();
    for k in ["delay_minutes", "at", "cron"] {
        if obj.contains_key(k) {
            given.push(k);
        }
    }
    if given.len() != 1 {
        return Err("Give exactly one of delay_minutes, at or cron.".into());
    }
    if obj.contains_key("time_zone") && given[0] != "cron" {
        return Err("time_zone applies only to cron.".into());
    }
    match given[0] {
        "delay_minutes" => {
            let delay = obj
                .get("delay_minutes")
                .and_then(Value::as_i64)
                .filter(|&d| d >= 1)
                .ok_or("delay_minutes is a whole number of minutes, at least 1.")?;
            if delay > 366 * 24 * 60 {
                return Err("Choose a time within a year.".into());
            }
            let ts = Timestamp::from_millisecond(now_ms() + delay * 60_000)
                .map_err(|_| "Invalid delay_minutes.".to_owned())?;
            Ok(ScheduleWhen::Once { at: ts.to_string() })
        }
        "at" => {
            let at = obj
                .get("at")
                .and_then(Value::as_str)
                .ok_or("at is an ISO 8601 date and time with its offset, e.g. 2026-12-01T09:00:00+01:00.")?;
            let ts: Timestamp = at
                .parse()
                .map_err(|_| "at is an ISO 8601 date and time with its offset, e.g. 2026-12-01T09:00:00+01:00.")?;
            Ok(ScheduleWhen::Once { at: ts.to_string() })
        }
        _ => {
            let cron = obj
                .get("cron")
                .and_then(Value::as_str)
                .ok_or("cron is a five-field cron expression and time_zone an IANA time zone.")?
                .trim()
                .to_owned();
            let time_zone = match obj.get("time_zone") {
                None => "UTC".to_owned(),
                Some(v) => v
                    .as_str()
                    .ok_or("cron is a five-field cron expression and time_zone an IANA time zone.")?
                    .to_owned(),
            };
            Ok(ScheduleWhen::Repeat { cron, time_zone })
        }
    }
}

fn schedule_agent_view(schedule: &Schedule) -> Value {
    let when_text = match &schedule.when {
        ScheduleWhen::Once { at } => format!("once, at {at}"),
        ScheduleWhen::Repeat { cron, time_zone } => format!("{cron} in {time_zone}"),
    };
    let next = if schedule.enabled {
        next_schedule_run(&schedule.when, Timestamp::now())
            .ok()
            .flatten()
            .map(|t| t.to_string())
    } else {
        None
    };
    json!({
        "id": schedule.id,
        "name": schedule.name,
        "message": summary(&schedule.prompt),
        "when": when_text,
        "next": next,
        "enabled": schedule.enabled,
        "setUpBy": if schedule.created_by == ScheduleCreator::Session { "this session" } else { "the user" },
        "lastRun": schedule.last_run,
    })
}



#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ServerDb;

    #[tokio::test]
    async fn delivery_completion_commits_exactly_one_reply_even_under_races() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::new(ServerDb::open(dir.path()).unwrap());
        let make = |reply| new_delivery(
            &SessionRef { target_id: "machine".into(), session_id: "agent".into() },
            DeliverySource::Session {
                thread_id: "thread".into(),
                hop: 1,
                from: ChannelMember {
                    target_id: "machine".into(), session_id: "sender".into(),
                    name: "Sender".into(), handle: "sender".into(),
                },
                reply,
            },
            Some("prompt".into()),
            None,
        );
        let original = make(false);
        store.insert_delivery("owner", &original).await.unwrap();
        let id = &original.id;
        // Fail the reply INSERT. Completion must roll back too.
        let finish = |d: &mut Delivery| d.state = DeliveryState::Done;
        assert!(store.update_delivery("owner", id, Some(original.clone()), finish).await.is_err());
        assert_eq!(store.active_deliveries("owner").await.unwrap(), vec![original.clone()]);

        let (done, failed) = tokio::join!(
            store.update_delivery("owner", id, Some(make(true)), finish),
            store.update_delivery("owner", id, Some(make(true)), |d| d.state = DeliveryState::Failed),
        );
        assert_ne!(done.unwrap().is_some(), failed.unwrap().is_some());
        let stale = store.update_delivery("owner", id, None, |d| d.state = DeliveryState::Sent).await.unwrap();
        assert!(stale.is_none());
        drop(store);
        let reopened = ChatStore::new(ServerDb::open(dir.path()).unwrap());
        assert_eq!(reopened.list_deliveries("owner").await.unwrap().len(), 2);
        let active = reopened.active_deliveries("owner").await.unwrap();
        assert_eq!(active.len(), 1);
        assert!(matches!(active[0].source, DeliverySource::Session { reply: true, .. }));
    }
}

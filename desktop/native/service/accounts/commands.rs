//! The commands that are not a pane's: trust answers, links and
//! sign-in, opening sessions, preferences, and the session and proxy forms.
use outpost_client::profiles::ProfileHost;
use super::{
    Accounts,
    api,
    auth::{Entry, SessionChoice, parse_entry, random_uuid, saved_session, server_origin, valid_uuid},
    prefs::{NotificationLevel, Preferences, scrollback_lines},
    sessions::{
        Change, EditForm, EditingSession, NewForm, local_read_source, local_session_source,
        local_start_command,
    },
};
use crate::service::{
    ServiceError,
    error::Result,
    types::{HarnessId, SessionRef},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn default_strong_notifications() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum Command {
    Answer {
        id: u64,
        answer: bool,
    },
    Link {
        value: String,
        window: Option<u64>,
    },
    Login {
        origin: String,
    },
    Cancel {
        origin: String,
    },
    Logout {
        origin: String,
    },
    Refresh,
    LocalServerState {
        starting: bool,
    },
    Forget,
    Choose {
        value: String,
        window: Option<u64>,
    },
    /// Reopen all tabs from last session: attach the session a saved pane showed.
    Reopen {
        session: String,
        slot: u64,
        window: Option<u64>,
    },
    OpenSession(OpenSession),
    Prefs {
        font_size: f64,
        sound: bool,
        #[serde(default)]
        notifications: NotificationLevel,
        #[serde(default = "default_strong_notifications")]
        strong_notifications: bool,
        #[serde(default)]
        image_paste_quality: crate::prefs::ImagePasteQuality,
        scrollback_lines: f64,
        unlimited_scrollback: bool,
        local_shell: Option<String>,
    },
    Targets {
        window: u64,
        origin: String,
        account_id: String,
    },
    Templates {
        window: u64,
        origin: String,
        account_id: String,
    },
    SaveTemplate {
        window: u64,
        origin: String,
        account_id: String,
        input: outpost_protocol::template::SessionTemplateInput,
    },
    Options {
        window: u64,
        origin: String,
        account_id: String,
        target: String,
    },
    Directories {
        window: u64,
        id: u64,
        origin: String,
        account_id: String,
        target: String,
        path: Option<String>,
    },
    Create {
        window: u64,
        origin: String,
        account_id: String,
        target: String,
        form: NewForm,
    },
    EditSession {
        pane: u64,
    },
    SaveSession {
        pane: u64,
        form: EditForm,
        source: Option<String>,
    },
    RestartSession {
        pane: u64,
    },
    StopSession {
        pane: u64,
    },
    SessionTodo {
        pane: u64,
        seq: u64,
    },
    SaveSessionTodo {
        pane: u64,
        seq: u64,
        input: outpost_protocol::session::SessionTodoInput,
    },
    SessionInfo {
        pane: u64,
        seq: u64,
    },
    /// Answered as `startCommand` with the same `seq`, so a slower answer never
    /// replaces a newer one.
    #[serde(rename = "startCommand")]
    PreviewStart {
        pane: u64,
        seq: u64,
        tool: String,
        conversation: String,
        draft: StartDraft,
    },
    SessionSource {
        pane: u64,
        form: EditForm,
    },
    ReadSessionSource {
        pane: u64,
        source: String,
    },
    Proxies(ProxyCommand),
    SaveProxy(ProxyCommand),
    RemoveProxy(ProxyCommand),
    TestProxy(ProxyCommand),
    Providers(ProxyCommand),
    SaveProvider(ProxyCommand),
    RemoveProvider(ProxyCommand),
    HistoryRetry {
        origin: String,
    },
    HistoryUseMirror {
        origin: String,
    },
    HistoryRefresh {
        origin: String,
    },
    DismissInstallations {
        origin: String,
        target: String,
    },
}

/// Open a session the CLI names, on whichever signed-in server has it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenSession {
    window: Option<u64>,
    session_id: Option<String>,
    origin: Option<String>,
    target_id: Option<String>,
    hostname: Option<String>,
    name: Option<String>,
    /// The attached session key comes from the pane, never from terminal output.
    pane_session: Option<String>,
}

/// The launch settings a start command depends on.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartDraft {
    instructions: String,
    model: String,
    #[serde(default)]
    context_window: String,
    #[serde(default)]
    reasoning_effort: String,
    args: String,
}

/// A machine's proxies, managed from the session form's Proxy field.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyCommand {
    window: u64,
    origin: String,
    account_id: String,
    target: String,
    id: Option<String>,
    /// Add or Edit proxy as typed (`ProxyForm`).
    #[serde(default)]
    form: Value,
}

impl ProxyCommand {
    fn scope(&self) -> Value {
        json!({ "window": self.window, "origin": self.origin, "accountId": self.account_id, "target": self.target })
    }
    fn id(&self) -> Result<&str> {
        self.id.as_deref().ok_or_else(|| ServiceError::new("Choose a proxy."))
    }
}

/// A window's session creation: the form it was for, and its request id.
pub(super) struct Creation {
    pub(super) origin: String,
    pub(super) account_id: String,
    key: String,
    id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum LookupKind {
    Targets,
    Templates,
    Options,
    Directories,
}

/// A lookup under way for a window; a newer one of its kind cancels it.
pub(super) struct Lookup {
    serial: u64,
    pub(super) origin: String,
    pub(super) account_id: String,
    pub(super) token: CancellationToken,
}

/// A session's name, from its title `name · machine`.
fn session_name(title: &str) -> &str {
    match title.rfind(" · ") {
        Some(at) if at > 0 => &title[..at],
        _ => title,
    }
}

impl Accounts {
    pub(super) async fn run(&self, command: Value) -> Result<()> {
        let command: Command =
            serde_json::from_value(command).map_err(|error| ServiceError::new(format!("Invalid command: {error}")))?;
        match command {
            Command::Answer { id, answer } => self.trust.answer(id, answer),
            Command::Link { value, window } => {
                if value.starts_with("outpost://login/") {
                    for session in self.complete_sign_in(&value).await?.unwrap_or_default() {
                        self.open(&session, window, None).await?;
                    }
                } else if let Some(launch) = self.connect(parse_entry(&value)?).await? {
                    self.panes().attach(launch, window, None).await?;
                }
                self.refresh().await;
            }
            Command::Login { origin } => {
                let origin = api::resolve_server_address(&self.client, &origin).await?;
                self.connect(Entry::server(origin)).await?;
                self.refresh().await;
            }
            Command::Cancel { origin } => self.cancel_sign_in(&server_origin(&origin)?),
            Command::Logout { origin } => {
                self.logout(&origin).await?;
                self.refresh().await;
            }
            Command::Refresh => self.refresh().await,
            Command::LocalServerState { starting } => {
                {
                    let mut state = self.state();
                    state.local_server_starting = starting;
                }
                self.snapshot();
                if !starting {
                    let detected = api::local_server_running(&self.client, super::LOCAL_SERVER_ORIGIN).await;
                    {
                        let mut state = self.state();
                        state.local_server_running = detected;
                    }
                    self.snapshot();
                    if detected {
                        self.refresh().await;
                    }
                }
            }
            Command::Forget => {
                self.recent.clear().await?;
                self.snapshot();
            }
            Command::Choose { value, window } => {
                let session =
                    self.known_session(&value).ok_or_else(|| ServiceError::new("Session is no longer available"))?;
                self.open(&session, window, None).await?;
            }
            Command::Reopen { session, slot, window } => self.reopen(&session, slot, window).await?,
            Command::OpenSession(request) => self.open_session(request).await?,
            Command::Prefs { font_size, sound, notifications, strong_notifications, image_paste_quality, scrollback_lines: lines, unlimited_scrollback, local_shell } => {
                let scrollback_lines =
                    scrollback_lines(lines).ok_or_else(|| ServiceError::new("Invalid terminal preferences."))?;
                let prefs =
                    Preferences { font_size, sound, notifications, strong_notifications, image_paste_quality, scrollback_lines, unlimited_scrollback, local_shell };
                self.prefs.set(prefs).await?;
                self.panes().set_scrollback(self.prefs.scrollback());
                self.emit_prefs();
            }
            Command::Targets { window, origin, account_id } => self.targets(window, origin, account_id).await?,
            Command::Templates { window, origin, account_id } => {
                self.templates(window, origin, account_id).await;
            }
            Command::SaveTemplate { window, origin, account_id, input } => {
                self.save_template(window, origin, account_id, input).await;
            }
            Command::Options { window, origin, account_id, target } => {
                self.options(window, origin, account_id, target).await?
            }
            Command::Directories { window, id, origin, account_id, target, path } => {
                self.directories(window, id, origin, account_id, target, path).await
            }
            Command::Create { window, origin, account_id, target, form } => {
                self.create(window, origin, account_id, target, form).await?
            }
            Command::EditSession { pane } => self.edit_session(pane).await?,
            Command::SaveSession { pane, form, source } => {
                let change = match source {
                    Some(source) => Change::Source(source),
                    None => Change::Form(Box::new(form)),
                };
                self.save_session(pane, change).await?
            }
            Command::RestartSession { pane } => {
                let session = self.panes().session(pane)?;
                self.session_server(&session.server, &session.account_id)?
                    .terminate(&session.target_id, &session.session_id)
                    .await?;
                self.panes().reconnect(pane);
            }
            Command::StopSession { pane } => {
                let session = self.panes().session(pane)?;
                self.session_server(&session.server, &session.account_id)?
                    .terminate(&session.target_id, &session.session_id)
                    .await?;
            }
            Command::SessionTodo { pane, seq } => {
                let result = async {
                    let session = self.panes().session(pane)?;
                    let todo = self
                        .session_server(&session.server, &session.account_id)?
                        .get_session_todo(&session.target_id, &session.session_id)
                        .await?;
                    Ok::<_, ServiceError>((session.key(), todo))
                }
                .await;
                match result {
                    Ok((session_key, todo)) => {
                        self.update_session_todo_count(&session_key, todo.pending_prompt_count());
                        let mut event = serde_json::to_value(todo)?;
                        merge(&mut event, json!({ "pane": pane, "seq": seq }));
                        self.outbox.emit("sessionTodo", event);
                    }
                    Err(error) => {
                        self.outbox.emit(
                            "sessionTodoError",
                            json!({
                                "pane": pane,
                                "seq": seq,
                                "kind": "load",
                                "message": error.message,
                            }),
                        );
                    }
                }
            }
            Command::SaveSessionTodo { pane, seq, input } => {
                let result = async {
                    let session = self.panes().session(pane)?;
                    let saved = self
                        .session_server(&session.server, &session.account_id)?
                        .save_session_todo(&session.target_id, &session.session_id, &input)
                        .await?;
                    Ok::<_, ServiceError>((session.key(), saved))
                }
                .await;
                match result {
                    Ok((session_key, saved)) => {
                        self.update_session_todo_count(&session_key, saved.pending_prompt_count());
                        let mut event = serde_json::to_value(saved)?;
                        merge(&mut event, json!({ "pane": pane, "seq": seq }));
                        self.outbox.emit("sessionTodoSaved", event);
                    }
                    Err(error) => {
                        self.outbox.emit(
                            "sessionTodoError",
                            json!({
                                "pane": pane,
                                "seq": seq,
                                "kind": "save",
                                "message": error.message,
                            }),
                        );
                    }
                }
            }
            Command::SessionInfo { pane, seq } => {
                self.session_info(pane, seq).await;
            }
            Command::PreviewStart { pane, seq, tool, conversation, draft } => {
                let Some(harness) = HarnessId::from_str_id(&tool) else {
                    return Ok(());
                };
                let _ = self.panes().session(pane)?;
                let context_window =
                    outpost_protocol::session::parse_opt_context_window(&draft.context_window)
                        .ok()
                        .flatten();
                let reasoning_effort =
                    outpost_protocol::session::parse_opt_reasoning_effort(&draft.reasoning_effort)
                        .ok()
                        .flatten();
                let start = local_start_command(
                    harness,
                    &conversation,
                    &draft.instructions,
                    &draft.model,
                    context_window,
                    reasoning_effort.as_deref(),
                    &draft.args,
                );
                let event = json!({ "pane": pane, "seq": seq, "command": start.command, "note": start.note });
                self.outbox.emit("startCommand", event);
            }
            Command::SessionSource { pane, form } => {
                let _ = self.panes().session(pane)?;
                let source = local_session_source(&form)?;
                self.outbox.emit("sessionSource", json!({ "pane": pane, "source": source }));
            }
            Command::ReadSessionSource { pane, source } => {
                let _ = self.panes().session(pane)?;
                let form = local_read_source(&source)?;
                let mut event = serde_json::to_value(form)?;
                event["pane"] = json!(pane);
                self.outbox.emit("sessionSourceRead", event);
            }
            Command::Proxies(command) => self.list_proxies(&command).await?,
            Command::SaveProxy(command) => {
                let server = self.session_server(&command.origin, &command.account_id)?;
                let saved = server.profiles().save_proxy(&command.target, command.form.clone(), command.id.as_deref()).await?;
                let mut event = command.scope();
                merge(&mut event, json!({ "id": saved.id, "added": command.id.is_none() }));
                self.outbox.emit("proxySaved", event);
                self.list_proxies(&command).await?;
            }
            Command::RemoveProxy(command) => {
                let server = self.session_server(&command.origin, &command.account_id)?;
                server.profiles().remove_proxy(&command.target, command.id()?).await?;
                self.list_proxies(&command).await?;
            }
            Command::TestProxy(command) => {
                let server = self.session_server(&command.origin, &command.account_id)?;
                let message = server.profiles().test_proxy(&command.target, command.id()?).await?;
                let mut event = command.scope();
                merge(&mut event, json!({ "id": command.id, "message": message }));
                self.outbox.emit("proxyTested", event);
            }
            Command::Providers(command) => self.list_providers(&command).await?,
            Command::SaveProvider(command) => {
                let server = self.session_server(&command.origin, &command.account_id)?;
                let saved = server.profiles().save_provider(&command.target, command.form.clone(), command.id.as_deref()).await?;
                let mut event = command.scope();
                merge(&mut event, json!({ "id": saved.id, "added": command.id.is_none() }));
                self.outbox.emit("providerSaved", event);
                self.list_providers(&command).await?;
            }
            Command::RemoveProvider(command) => {
                let server = self.session_server(&command.origin, &command.account_id)?;
                let id = command.id.as_deref().ok_or_else(|| ServiceError::new("Choose a provider."))?;
                server.profiles().remove_provider(&command.target, id).await?;
                self.list_providers(&command).await?;
            }
            Command::HistoryRetry { origin } => {
                let origin = outpost_client::workspace::address(&origin)?;
                self.run_history_action(&origin, api::Call::post("/history/retry")).await?;
            }
            Command::HistoryUseMirror { origin } => {
                let origin = outpost_client::workspace::address(&origin)?;
                let call = api::Call::new(reqwest::Method::PUT, "/history/config")
                    .json(json!({ "source": "hf-mirror" }));
                self.run_history_action(&origin, call).await?;
            }
            Command::HistoryRefresh { origin } => {
                let origin = outpost_client::workspace::address(&origin)?;
                self.run_history_action(&origin, api::Call::post("/history/refresh")).await?;
            }
            Command::DismissInstallations { origin, target } => {
                let origin = outpost_client::workspace::address(&origin)?;
                self.dismiss_installations(&origin, &target).await?;
            }
        }
        Ok(())
    }

    /// The account's machines, for New session's Machine field.
    async fn targets(&self, window: u64, origin: String, account_id: String) -> Result<()> {
        let (serial, token) = self.start_lookup(LookupKind::Targets, window, &origin, &account_id);
        let result = async { self.session_server(&origin, &account_id)?.targets(&token).await }.await;
        self.finish_lookup(LookupKind::Targets, window, serial);
        match result {
            _ if token.is_cancelled() => Ok(()),
            Ok(targets) => {
                let event = json!({ "window": window, "origin": origin, "accountId": account_id, "targets": targets });
                self.outbox.emit("targets", event);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// The account's reusable session templates, for New session's "Use a template" field.
    async fn templates(&self, window: u64, origin: String, account_id: String) {
        let (serial, token) = self.start_lookup(LookupKind::Templates, window, &origin, &account_id);
        let result = async { self.session_server(&origin, &account_id)?.templates(&token).await }.await;
        self.finish_lookup(LookupKind::Templates, window, serial);
        if token.is_cancelled() {
            return;
        }
        match result {
            Ok(templates) => {
                self.outbox.emit(
                    "templates",
                    json!({
                        "window": window,
                        "origin": origin,
                        "accountId": account_id,
                        "templates": templates,
                    }),
                );
            }
            Err(error) => {
                self.outbox.emit(
                    "templatesError",
                    json!({
                        "window": window,
                        "origin": origin,
                        "accountId": account_id,
                        "message": error.message,
                    }),
                );
            }
        }
    }

    /// Save the current New Session form as a reusable template.
    async fn save_template(
        &self,
        window: u64,
        origin: String,
        account_id: String,
        input: outpost_protocol::template::SessionTemplateInput,
    ) {
        let result = async {
            let server = self.session_server(&origin, &account_id)?;
            server.save_template(&input).await
        }
        .await;
        match result {
            Ok(saved) => {
                self.outbox.emit(
                    "templateSaved",
                    json!({
                        "window": window,
                        "origin": origin,
                        "accountId": account_id,
                        "template": saved,
                    }),
                );
            }
            Err(error) => {
                self.outbox.emit(
                    "templateSaveError",
                    json!({
                        "window": window,
                        "origin": origin,
                        "accountId": account_id,
                        "message": error.message,
                        "field": error.field,
                    }),
                );
            }
        }
    }

    /// What New session can choose on the machine.
    async fn options(&self, window: u64, origin: String, account_id: String, target: String) -> Result<()> {
        let (serial, token) = self.start_lookup(LookupKind::Options, window, &origin, &account_id);
        let result = async { self.session_server(&origin, &account_id)?.options(&target, &token).await }.await;
        self.finish_lookup(LookupKind::Options, window, serial);
        match result {
            _ if token.is_cancelled() => Ok(()),
            Ok(mut options) => {
                merge(
                    &mut options,
                    json!({ "window": window, "origin": origin, "accountId": account_id, "target": target }),
                );
                self.outbox.emit("options", options);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Directory suggestions as the person types a path; a failure answers the
    /// suggestion request with its message.
    async fn directories(
        &self,
        window: u64,
        id: u64,
        origin: String,
        account_id: String,
        target: String,
        path: Option<String>,
    ) {
        let (serial, token) = self.start_lookup(LookupKind::Directories, window, &origin, &account_id);
        let prefix = path.as_deref().unwrap_or_default();
        let result = async { self.session_server(&origin, &account_id)?.directories(&target, prefix, &token).await };
        let result = result.await;
        self.finish_lookup(LookupKind::Directories, window, serial);
        if token.is_cancelled() {
            return;
        }
        let mut event =
            json!({ "window": window, "id": id, "origin": origin, "accountId": account_id, "target": target });
        if let Some(path) = path {
            event["path"] = json!(path);
        }
        match result {
            Ok(found) => merge(&mut event, found),
            Err(error) => event["error"] = json!(error.message),
        }
        self.outbox.emit("directories", event);
    }

    /// Save Edit session against the revision it loaded, and ask a running session
    /// whether to restart now, showing what the restart runs.
    async fn save_session(&self, pane: u64, change: Change) -> Result<()> {
        let editing = self.state().editing.get(&pane).cloned();
        let editing = editing.ok_or_else(|| ServiceError::new("Open Edit session again to save it."))?;
        let session = self.panes().session(pane)?;
        let saved = self
            .session_server(&session.server, &session.account_id)?
            .save(&session.target_id, &session.session_id, &editing, change)
            .await?;
        self.state().editing.remove(&pane);
        self.outbox.emit("session", json!({ "pane": pane, "title": saved.name, "tool": saved.tool }));
        self.outbox.emit(
            "sessionSaved",
            json!({
                "pane": pane,
                "restart": saved.restart,
                "name": saved.name,
                "tool": saved.tool_label,
                "rootDir": saved.root_dir,
                "command": saved.command,
                "working": saved.working,
            }),
        );
        Ok(())
    }

    /// Attach a pane to the session with a fresh launch.
    async fn open(&self, session: &SessionRef, window: Option<u64>, slot: Option<u64>) -> Result<()> {
        let launch = self.launch(session, None).await?;
        self.panes().attach(launch, window, slot).await
    }

    fn start_lookup(&self, kind: LookupKind, window: u64, origin: &str, account_id: &str) -> (u64, CancellationToken) {
        let mut state = self.state();
        let serial = state.next_serial();
        let token = self.lifetime.child_token();
        let lookup =
            Lookup { serial, origin: origin.to_owned(), account_id: account_id.to_owned(), token: token.clone() };
        if let Some(previous) = state.lookups.insert((kind, window), lookup) {
            previous.token.cancel();
        }
        (serial, token)
    }

    fn finish_lookup(&self, kind: LookupKind, window: u64, serial: u64) {
        let mut state = self.state();
        if state.lookups.get(&(kind, window)).is_some_and(|lookup| lookup.serial == serial) {
            state.lookups.remove(&(kind, window));
        }
    }

    async fn reopen(&self, key: &str, slot: u64, window: Option<u64>) -> Result<()> {
        let session =
            saved_session(key).ok_or_else(|| ServiceError::new("The tab names no session Outpost can open."))?;
        if !self.logins.owns(&session) {
            return Err(ServiceError::new(format!("Sign in to {} again to reopen this session.", session.server)));
        }
        if self.panes().is_open(&session.key()) {
            self.outbox.emit("reopened", json!({ "window": window, "slot": slot }));
            return Ok(());
        }
        self.open(&session, window, Some(slot)).await
    }

    // A CLI-created session can be opened before it appears in the catalogue.
    async fn open_and_refresh(&self, session: &SessionRef, window: Option<u64>) -> Result<()> {
        self.open(session, window, None).await?;
        let this = self.this()?;
        tokio::spawn(async move { this.refresh().await });
        Ok(())
    }

    async fn open_session(&self, request: OpenSession) -> Result<()> {
        let filled =
            |value: &Option<String>| value.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        let session_id = request.session_id.as_deref().map(str::trim).unwrap_or_default();
        if !valid_uuid(session_id) {
            return Err(ServiceError::new("Invalid open-session request."));
        }
        let preferred = request
            .origin
            .as_deref()
            .filter(|origin| !origin.trim().is_empty())
            .and_then(|o| outpost_client::workspace::address(o).ok());
        let target_id = filled(&request.target_id);
        let pane = request.pane_session.as_deref().and_then(saved_session);
        // The enrolled machine only knows its direct origin. Keep the pane's
        // account and route for a session on that same machine, even on error.
        if let Some(source) = &pane
            && target_id.as_ref() == Some(&source.target_id)
        {
            let session = SessionRef { session_id: session_id.to_owned(), ..source.clone() };
            return self.open_and_refresh(&session, request.window).await;
        }
        let pane_server = pane.map(|s| s.server);
        let signed_in = self.logins.list();
        // A machine enrolled outbound names its exact server and machine: try that first.
        if let (Some(origin), Some(target_id)) = (&preferred, &target_id)
            && let Some(login) = signed_in.iter().find(|login| login.key == *origin)
        {
            let session = SessionRef {
                server: origin.clone(),
                account_id: login.credential.account.id.clone(),
                target_id: target_id.clone(),
                session_id: session_id.to_owned(),
            };
            if self.open_and_refresh(&session, request.window).await.is_ok() {
                return Ok(());
            }
        }
        let find = || {
            let state = self.state();
            let matches: Vec<&SessionChoice> = state
                .catalogue
                .iter()
                .filter(|choice| choice.session.session_id == session_id && self.logins.owns(&choice.session))
                .collect();
            let on_server = |server: &Option<String>| {
                server.as_ref().and_then(|server| matches.iter().find(|choice| choice.session.server == *server))
            };
            on_server(&preferred)
                .or_else(|| on_server(&pane_server))
                .or_else(|| {
                    let target_id = target_id.as_ref()?;
                    matches.iter().find(|choice| choice.session.target_id == *target_id)
                })
                .or(matches.first())
                .map(|choice| choice.session.clone())
        };
        let found = match find() {
            Some(session) => Some(session),
            None => {
                self.refresh().await;
                find()
            }
        };
        if let Some(session) = found {
            return self.open(&session, request.window, None).await;
        }
        if signed_in.is_empty() {
            return Err(ServiceError::new("Sign in to an Outpost server first to open sessions from the CLI."));
        }
        let label = filled(&request.name).map_or_else(|| session_id.to_owned(), |name| format!("\"{name}\""));
        let hint = match (&preferred, request.hostname.as_deref().filter(|host| !host.is_empty())) {
            (Some(origin), _) => format!(" ({origin})"),
            (None, Some(host)) => format!(" on {host}"),
            (None, None) => String::new(),
        };
        Err(ServiceError::new(format!("Could not find session {label}{hint} in your signed-in Outpost servers.")))
    }

    /// Create a session, or fork the one a pane shows, and open it. A retry of the
    /// same form from the same window reuses its request id.
    async fn create(
        &self,
        window: u64,
        origin: String,
        account_id: String,
        target: String,
        form: NewForm,
    ) -> Result<()> {
        let server = self.session_server(&origin, &account_id)?;
        let fork = match &form.fork {
            Some(fork) => {
                let source = self.panes().session(fork.pane)?;
                if source.server != origin || source.account_id != account_id || source.target_id != target {
                    return Err(ServiceError::new("A fork runs on the same machine as its session."));
                }
                Some((source.session_id, fork.branch.trim().to_owned()))
            }
            None => None,
        };
        let input = form.to_input(fork)?;
        let key = serde_json::to_string(&json!([origin, account_id, target, input]))?;
        let request_id = {
            let mut state = self.state();
            let fresh = || Creation {
                origin: origin.clone(),
                account_id: account_id.clone(),
                key: key.clone(),
                id: random_uuid(),
            };
            let creation = state.creations.entry(window).or_insert_with(fresh);
            if creation.key != key {
                *creation = fresh();
            }
            creation.id.clone()
        };
        let created = server.create(&target, &input, &request_id).await?;
        self.open(&created.session, Some(window), None).await?;
        self.state().creations.remove(&window);
        Ok(())
    }

    /// Fetch rich read-only session details for the Session Info drawer.
    async fn session_info(&self, pane: u64, seq: u64) {
        let result = async {
            let session_ref = self.panes().session(pane)?;
            let server = self.session_server(&session_ref.server, &session_ref.account_id)?;
            let (details, todo) = futures_util::future::join(
                server.details(&session_ref.target_id, &session_ref.session_id),
                server.get_session_todo(&session_ref.target_id, &session_ref.session_id),
            )
            .await;
            let mut session = details?.session;
            let todo_count = todo.ok().map(|t| t.pending_prompt_count());
            if let Some(count) = todo_count {
                session.pending_prompts = count;
            }
            let provider_id = session.config.launch.provider.clone();
            let proxy_id = session.config.launch.proxy.clone();
            let (provider, proxy) = futures_util::future::join(
                async {
                    let id = provider_id.as_deref()?;
                    let listed = server.profiles().providers(&session_ref.target_id).await.ok()?;
                    listed.into_iter().find(|p| p.view.id == id)
                },
                async {
                    let id = proxy_id.as_deref()?;
                    let (listed, _) = server.profiles().proxies(&session_ref.target_id).await.ok()?;
                    listed.into_iter().find(|p| p.view.id == id)
                },
            )
            .await;

            let machine = {
                let state = self.state();
                let here: Vec<&SessionChoice> = state
                    .catalogue
                    .iter()
                    .filter(|choice| {
                        let listed = &choice.session;
                        listed.server == session_ref.server
                            && listed.account_id == session_ref.account_id
                            && listed.target_id == session_ref.target_id
                    })
                    .collect();
                here.iter()
                    .find_map(|choice| choice.machine.as_deref().filter(|m| !m.is_empty()))
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        let prefix = format!("{} · ", session.name);
                        here.iter()
                            .find(|choice| choice.session.session_id == session_ref.session_id)
                            .and_then(|choice| choice.title.strip_prefix(&prefix))
                            .or_else(|| {
                                here.iter().find_map(|choice| {
                                    choice.title.split_once(" · ").map(|(_, m)| m)
                                })
                            })
                            .unwrap_or("")
                            .to_owned()
                    })
            };

            let login = server.login();
            let is_local = super::is_local_server_origin(&session_ref.server);
            let server_name = login
                .server
                .as_ref()
                .map(|s| s.name.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if is_local {
                        "Local Outpost".to_owned()
                    } else {
                        session_ref.server.clone()
                    }
                });
            let account_name = login.credential.account.name.clone();
            let account_email = login.credential.account.email.clone();
            let start = local_start_command(
                session.tool,
                session.conversation.as_deref().unwrap_or(""),
                session.config.launch.instructions.as_deref().unwrap_or(""),
                session.config.launch.model.as_deref().unwrap_or(""),
                session.config.launch.context_window,
                session.config.launch.reasoning_effort.as_deref(),
                &session.config.launch.args,
            );

            if let Some(count) = todo_count {
                self.update_session_todo_count(&session_ref.key(), count);
            } else if session.pending_prompts > 0 {
                self.update_session_todo_count(&session_ref.key(), session.pending_prompts);
            }

            Ok::<_, ServiceError>(json!({
                "pane": pane,
                "seq": seq,
                "origin": session_ref.server,
                "serverName": server_name,
                "isLocalServer": is_local,
                "accountName": account_name,
                "accountEmail": account_email,
                "targetId": session_ref.target_id,
                "machine": machine,
                "session": session,
                "startCommand": start.command,
                "startCommandNote": start.note,
                "provider": provider.map(|p| json!({
                    "id": p.view.id,
                    "name": p.view.name,
                    "api": p.view.api,
                    "baseUrl": p.view.base_url,
                    "model": p.view.model,
                    "summary": p.summary,
                })),
                "proxy": proxy.map(|p| json!({
                    "id": p.view.id,
                    "name": p.view.name,
                    "type": p.view.kind,
                    "host": p.view.host,
                    "port": p.view.port,
                    "tls": p.view.tls,
                    "summary": p.summary,
                })),
            }))
        }
        .await;
        match result {
            Ok(event) => self.outbox.emit("sessionInfo", event),
            Err(error) => {
                self.outbox.emit(
                    "sessionInfoError",
                    json!({
                        "pane": pane,
                        "seq": seq,
                        "message": error.message,
                    }),
                );
            }
        }
    }

    /// Edit session: the pane's session settings for the form, with the names taken
    /// on its machine, for a fork's name, and the machine's name, for Manage proxies.
    async fn edit_session(&self, pane: u64) -> Result<()> {
        let session = self.panes().session(pane)?;
        let loaded = self
            .session_server(&session.server, &session.account_id)?
            .form(&session.target_id, &session.session_id)
            .await?;
        let (taken, machine) = {
            let mut state = self.state();
            state.editing.insert(
                pane,
                EditingSession {
                    revision: loaded.revision,
                    baseline: loaded.baseline,
                },
            );
            let here: Vec<&SessionChoice> = state
                .catalogue
                .iter()
                .filter(|choice| {
                    let listed = &choice.session;
                    listed.server == session.server
                        && listed.account_id == session.account_id
                        && listed.target_id == session.target_id
                })
                .collect();
            let machine = here
                .iter()
                .find_map(|choice| choice.machine.as_deref().filter(|m| !m.is_empty()))
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let prefix = format!("{} · ", loaded.form.name);
                    here.iter()
                        .find(|choice| choice.session.session_id == session.session_id)
                        .and_then(|choice| choice.title.strip_prefix(&prefix))
                        .or_else(|| {
                            here.iter()
                                .find_map(|choice| choice.title.split_once(" · ").map(|(_, m)| m))
                        })
                        .unwrap_or("")
                        .to_owned()
                });
            let suffix = (!machine.is_empty()).then(|| format!(" · {machine}"));
            let taken: Vec<String> = here
                .iter()
                .map(|choice| {
                    suffix
                        .as_deref()
                        .and_then(|s| choice.title.strip_suffix(s))
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| session_name(&choice.title))
                        .to_owned()
                })
                .collect();
            (taken, machine)
        };
        let mut event = serde_json::to_value(&loaded.form)?;
        merge(
            &mut event,
            json!({
                "pane": pane,
                "origin": session.server,
                "accountId": session.account_id,
                "target": session.target_id,
                "conversations": loaded.conversations,
                "remembered": loaded.remembered,
                "taken": taken,
                "machine": machine,
            }),
        );
        self.outbox.emit("sessionSettings", event);
        Ok(())
    }

    /// Send the machine's proxies, as Manage proxies lists them.
    async fn list_proxies(&self, command: &ProxyCommand) -> Result<()> {
        let server = self.session_server(&command.origin, &command.account_id)?;
        let (proxies, defaults) = server.profiles().proxies(&command.target).await?;
        let mut event = command.scope();
        merge(&mut event, json!({ "proxies": proxies, "defaults": defaults }));
        self.outbox.emit("proxies", event);
        Ok(())
    }

    /// Send the machine's 3rd-party providers, as Manage providers lists them.
    async fn list_providers(&self, command: &ProxyCommand) -> Result<()> {
        let server = self.session_server(&command.origin, &command.account_id)?;
        let providers = server.profiles().providers(&command.target).await?;
        let mut event = command.scope();
        merge(&mut event, json!({ "providers": providers }));
        self.outbox.emit("providers", event);
        Ok(())
    }
}

/// Add an object's fields to another object.
fn merge(target: &mut Value, fields: Value) {
    if let (Value::Object(target), Value::Object(fields)) = (target, fields) {
        target.extend(fields);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_read_as_the_app_sends_them() {
        let refresh: Command = serde_json::from_value(json!({"op":"refresh","window":1})).unwrap();
        assert!(matches!(refresh, Command::Refresh));
        let open: Command = serde_json::from_value(json!({
            "op":"openSession","window":2,"sessionId":"s","name":null,"origin":null,"targetId":"m","paneSession":null
        }))
        .unwrap();
        assert!(matches!(open, Command::OpenSession(OpenSession { window: Some(2), name: None, .. })));
        let proxy: Command = serde_json::from_value(json!({
            "op":"saveProxy","window":1,"origin":"o","accountId":"a","target":"m","id":null,"form":{"name":"x"}
        }))
        .unwrap();
        assert!(matches!(proxy, Command::SaveProxy(ProxyCommand { id: None, .. })));
        let error = serde_json::from_value::<Command>(json!({"op":"nope"})).err().unwrap();
        assert!(error.to_string().contains("unknown variant"));
    }

    #[test]
    fn names_come_from_titles() {
        assert_eq!(session_name("Billing · Devbox"), "Billing");
        assert_eq!(session_name("a · b · Devbox"), "a · b");
        assert_eq!(session_name("Plain"), "Plain");
        assert_eq!(session_name(" · Devbox"), " · Devbox");
    }
}

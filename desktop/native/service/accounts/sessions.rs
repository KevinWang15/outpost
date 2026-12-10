//! One saved login's session, proxy, and provider requests.
//!
//! All form validation, start-command preview, JSON source formatting/parsing,
//! and diff computation run locally in Rust via `outpost-protocol`, talking
//! directly to `outpost-server`'s typed `/api/desktop/*` endpoints.
use super::{
    Accounts,
    api::{self, Call},
    auth::{ListedSession, MAX_SAFE_INTEGER, SessionChoice, parse, text, valid_id},
    catalogue::{Target, parse_targets},
    logins::SavedLogin,
};
use crate::service::{
    ServiceError,
    error::Result,
    types::{HARNESS_COUNT, is_harness_id},
};
use outpost_protocol::{
    harness::{HarnessId, StartCommandPreview, preview_start_command},
    provider::{MAX_PROVIDERS, ProviderApi, ProviderInput, is_provider_id},
    proxy::{MAX_PROXIES, ProxyInput, ProxyType, is_proxy_id},
    session::{
        DeliveryMode, ForkInput, LaunchSettings, McpServer, Session, SessionInput, SessionSettings,
        SessionTodo, SessionTodoInput,
    },
    validate::Patch,
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// A machine allows a proxy test 30 seconds, and the server 45.
const PROXY_TEST_TIMEOUT: Duration = Duration::from_secs(50);

/// A form's launch settings as typed (`LaunchDraftValues`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Draft {
    instructions: String,
    model: String,
    mode: String,
    /// The mcpServers JSON object, or empty for none.
    servers: String,
    args: String,
    env: Vec<EnvVar>,
    /// The machine proxy's id, or empty for none.
    proxy: String,
    /// The machine 3rd-party provider's id, or empty for none.
    #[serde(default)]
    provider: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct EnvVar {
    name: String,
    value: String,
}

impl Draft {
    fn from_launch(launch: &LaunchSettings) -> Self {
        let servers = if launch.mcp_servers.is_empty() {
            String::new()
        } else {
            serde_json::to_string_pretty(&launch.mcp_servers).unwrap_or_default()
        };
        Self {
            instructions: launch.instructions.clone().unwrap_or_default(),
            model: launch.model.clone().unwrap_or_default(),
            mode: launch.mode.clone().unwrap_or_default(),
            servers,
            args: launch.args.clone(),
            env: launch
                .env
                .iter()
                .map(|(name, value)| EnvVar {
                    name: name.clone(),
                    value: value.clone(),
                })
                .collect(),
            proxy: launch.proxy.clone().unwrap_or_default(),
            provider: launch.provider.clone().unwrap_or_default(),
        }
    }

    fn to_launch(&self) -> Result<LaunchSettings> {
        let mut seen = HashSet::with_capacity(self.env.len());
        let mut env = BTreeMap::new();
        for row in &self.env {
            if !seen.insert(row.name.as_str()) {
                return Err(ServiceError::new("Environment variable names must be unique.")
                    .with_status(400)
                    .with_field("env"));
            }
            env.insert(row.name.clone(), row.value.clone());
        }
        let mcp_servers: BTreeMap<String, McpServer> = if self.servers.trim().is_empty() {
            BTreeMap::new()
        } else {
            serde_json::from_str(&self.servers).map_err(|err| {
                ServiceError::new(format!("MCP servers are not valid JSON: {err}"))
                    .with_status(400)
                    .with_field("mcpServers")
            })?
        };
        let opt = |s: &str| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        Ok(LaunchSettings {
            instructions: opt(&self.instructions),
            model: opt(&self.model),
            mode: opt(&self.mode),
            mcp_servers,
            args: self.args.clone(),
            env,
            proxy: (!self.proxy.is_empty()).then(|| self.proxy.clone()),
            provider: (!self.provider.is_empty()).then(|| self.provider.clone()),
        })
    }
}

/// Edit session's form (`EditForm`), as typed or as filled from a `Session`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EditForm {
    pub(super) name: String,
    tool: String,
    root_dir: String,
    /// The conversation to resume, or empty for a new one.
    conversation: String,
    delivery: DeliveryMode,
    draft: Draft,
}

impl EditForm {
    fn from_settings(settings: &SessionSettings) -> Self {
        Self {
            name: settings.name.clone(),
            tool: settings.tool.as_str().to_owned(),
            root_dir: settings.root_dir.clone(),
            conversation: settings.conversation.clone().unwrap_or_default(),
            delivery: settings.delivery,
            draft: Draft::from_launch(&settings.launch),
        }
    }

    fn to_settings(&self) -> Result<SessionSettings> {
        let tool = HarnessId::from_str_id(&self.tool)
            .ok_or_else(|| ServiceError::new("Invalid coding tool.").with_status(400).with_field("tool"))?;
        let launch = self.draft.to_launch()?;
        let conv = self.conversation.trim();
        Ok(SessionSettings {
            name: self.name.trim().to_owned(),
            tool,
            root_dir: self.root_dir.trim().to_owned(),
            conversation: (!conv.is_empty()).then(|| conv.to_owned()),
            delivery: self.delivery,
            launch,
        })
    }
}

/// Snapshot kept while Edit session is open so saving computes the minimal `SessionUpdate`.
#[derive(Clone, Debug)]
pub(super) struct EditingSession {
    pub(super) revision: u64,
    pub(super) baseline: SessionSettings,
}

/// New session's form as the app sends it: fields as typed.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NewForm {
    name: String,
    tool: String,
    root_dir: String,
    /// The person confirmed the directory is new: create it.
    #[serde(default)]
    create_directory: bool,
    draft: Draft,
    /// A fork: a new session from the session in that pane.
    pub(super) fork: Option<ForkFrom>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct ForkFrom {
    pub(super) pane: u64,
    /// A new Git branch to work on, or empty for the session's directory.
    #[serde(default)]
    pub(super) branch: String,
}

impl NewForm {
    /// Convert and validate locally into `outpost_protocol::session::SessionInput`.
    pub(super) fn to_input(&self, fork: Option<(String, String)>) -> Result<SessionInput> {
        let tool = HarnessId::from_str_id(&self.tool)
            .ok_or_else(|| ServiceError::new("Invalid coding tool.").with_status(400).with_field("tool"))?;
        let launch = self.draft.to_launch()?;
        let input = SessionInput {
            name: self.name.trim().to_owned(),
            root_dir: self.root_dir.trim().to_owned(),
            create_directory: Some(self.create_directory),
            tool,
            instructions: launch.instructions,
            model: launch.model,
            mode: launch.mode,
            mcp_servers: (!launch.mcp_servers.is_empty()).then_some(launch.mcp_servers),
            args: (!launch.args.is_empty()).then_some(launch.args),
            env: (!launch.env.is_empty()).then_some(launch.env),
            proxy: launch.proxy,
            provider: launch.provider,
            fork: fork.map(|(session, branch)| ForkInput {
                session,
                branch: (!branch.is_empty()).then_some(branch),
            }),
        };
        input.validate()?;
        Ok(input)
    }
}

/// Edit session's settings of a session, and the revision + baseline a save changes.
#[derive(Debug)]
pub(super) struct SessionForm {
    pub(super) revision: u64,
    pub(super) baseline: SessionSettings,
    pub(super) form: EditForm,
    pub(super) conversations: BTreeMap<String, String>,
    pub(super) remembered: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct DesktopSessionResponse {
    session: Session,
    conversations: BTreeMap<String, String>,
    remembered: BTreeMap<String, Vec<String>>,
}

/// A saved session: what the restart question shows.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Saved {
    pub(super) name: String,
    pub(super) tool: String,
    pub(super) tool_label: String,
    pub(super) root_dir: String,
    pub(super) restart: bool,
    pub(super) command: String,
    pub(super) working: bool,
}

/// What Edit session saves: the form, or Edit source's document.
pub(super) enum Change {
    Form(Box<EditForm>),
    Source(String),
}

/// Compute the next-start command preview locally via `outpost-protocol`.
pub(super) fn local_start_command(
    tool: HarnessId,
    conversation: &str,
    instructions: &str,
    model: &str,
    args: &str,
) -> StartCommandPreview {
    fn non_empty(s: &str) -> Option<&str> {
        let t = s.trim();
        (!t.is_empty()).then_some(t)
    }
    preview_start_command(
        tool,
        non_empty(instructions),
        non_empty(model),
        args,
        non_empty(conversation),
    )
}

/// Format an EditForm into pretty JSON source locally (matching the web's Edit source).
pub(super) fn local_session_source(form: &EditForm) -> Result<String> {
    let settings = form.to_settings()?;
    Ok(serde_json::to_string_pretty(&settings)?)
}

/// Parse and validate JSON source into `SessionSettings` locally via `outpost-protocol`.
pub(super) fn parse_session_source(source: &str) -> Result<SessionSettings> {
    let settings: SessionSettings = serde_json::from_str(source).map_err(|err| {
        ServiceError::new(format!("This is not valid JSON: {err}")).with_status(400)
    })?;
    settings.validate()?;
    Ok(settings)
}

/// Parse and validate JSON source back into an `EditForm` locally.
pub(super) fn local_read_source(source: &str) -> Result<EditForm> {
    let settings = parse_session_source(source)?;
    Ok(EditForm::from_settings(&settings))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyFormInput {
    name: String,
    #[serde(rename = "type")]
    kind: ProxyType,
    host: String,
    port: String,
    username: String,
    password: String,
    #[serde(default)]
    clear_password: bool,
    #[serde(default)]
    tls: bool,
    #[serde(default)]
    skip_tls_verify: bool,
    #[serde(default)]
    no_proxy: String,
}

fn parse_proxy_form(value: Value, editing: bool) -> Result<ProxyInput> {
    let form: ProxyFormInput = serde_json::from_value(value)
        .map_err(|_| ServiceError::new("Invalid proxy settings.").with_status(400))?;
    let port: u16 = form
        .port
        .trim()
        .parse()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| ServiceError::new("Enter a port from 1 to 65535.").with_status(400))?;
    let username = {
        let u = form.username.trim();
        (!u.is_empty()).then(|| u.to_owned())
    };
    let password = if form.clear_password || username.is_none() {
        Patch::Set(None)
    } else if !form.password.is_empty() {
        Patch::Set(Some(form.password))
    } else if editing {
        Patch::Unchanged
    } else {
        Patch::Set(None)
    };
    let no_proxy: Vec<String> = form
        .no_proxy
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let input = ProxyInput {
        name: form.name.trim().to_owned(),
        kind: form.kind,
        host: form.host.trim().to_owned(),
        port,
        username,
        password,
        tls: form.tls,
        skip_tls_verify: form.skip_tls_verify,
        no_proxy,
    };
    input.validate()?;
    Ok(input)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderFormInput {
    name: String,
    api: ProviderApi,
    base_url: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    skip_tls_verify: bool,
}

fn parse_provider_form(value: Value, editing: bool) -> Result<ProviderInput> {
    let form: ProviderFormInput = serde_json::from_value(value)
        .map_err(|_| ServiceError::new("Invalid provider settings.").with_status(400))?;
    let opt = |s: &str| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_owned())
    };
    let input = ProviderInput {
        name: form.name.trim().to_owned(),
        api: form.api,
        base_url: form.base_url.trim().to_owned(),
        model: opt(&form.model),
        skip_tls_verify: form.skip_tls_verify,
        api_key: opt(&form.api_key),
    };
    input.validate(editing)?;
    Ok(input)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    tools: Vec<String>,
    missing: Vec<String>,
    proxies: Vec<ProxyChoice>,
    #[serde(default)]
    providers: Vec<ProviderChoice>,
    #[serde(default)]
    broken_tools: Vec<Value>,
    #[serde(default)]
    installations: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct ProxyChoice {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct ProviderChoice {
    id: String,
    name: String,
    api: String,
    #[serde(default)]
    model: Option<String>,
}

/// A proxy as the server shows it (`ProxyView`): never its password.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProxyView {
    pub(super) id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    host: String,
    port: i64,
    #[serde(deserialize_with = "Option::deserialize")]
    username: Option<String>,
    tls: bool,
    skip_tls_verify: bool,
    no_proxy: Vec<String>,
    has_password: bool,
}

impl ProxyView {
    fn valid(&self) -> bool {
        is_proxy_id(&self.id)
            && text(&self.name, 80)
            && ["http", "socks5"].contains(&self.kind.as_str())
            && text(&self.host, 253)
            && self.username.as_deref().is_none_or(|username| text(username, 255))
            && self.no_proxy.len() <= 64
            && self.no_proxy.iter().all(|entry| text(entry, 253))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ListedProxy {
    #[serde(flatten)]
    view: ProxyView,
    summary: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyDefaults {
    no_proxy: Vec<String>,
    ports: BTreeMap<String, u16>,
}

#[derive(Debug, Deserialize)]
struct ProxyList {
    proxies: Vec<ListedProxy>,
    defaults: ProxyDefaults,
}

#[derive(Debug, Deserialize)]
struct ProxyTest {
    message: String,
}

/// A 3rd-party provider as the server shows it (`ProviderView`): never its token.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProviderView {
    pub(super) id: String,
    name: String,
    api: String,
    base_url: String,
    #[serde(deserialize_with = "Option::deserialize")]
    model: Option<String>,
    #[serde(default)]
    skip_tls_verify: bool,
    has_api_key: bool,
}

impl ProviderView {
    fn valid(&self) -> bool {
        is_provider_id(&self.id)
            && text(&self.name, 80)
            && ProviderApi::ALL.iter().any(|a| a.as_str() == self.api)
            && text(&self.base_url, 2048)
            && self.model.as_deref().is_none_or(|model| text(model, 200))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ListedProvider {
    #[serde(flatten)]
    view: ProviderView,
    summary: String,
}

#[derive(Debug, Deserialize)]
struct ProviderList {
    providers: Vec<ListedProvider>,
}

fn target_path(target_id: &str) -> Result<String> {
    if !valid_id(target_id) {
        return Err(ServiceError::new("Choose a machine."));
    }
    Ok(format!("/targets/{target_id}"))
}

fn session_path(target_id: &str, session_id: &str) -> Result<String> {
    if !valid_id(session_id) {
        return Err(ServiceError::new("Choose a session."));
    }
    Ok(format!("{}/sessions/{session_id}", target_path(target_id)?))
}

fn proxy_path(target_id: &str, proxy_id: Option<&str>) -> Result<String> {
    match proxy_id {
        Some(id) if !is_proxy_id(id) => Err(ServiceError::new("Choose a proxy.")),
        Some(id) => Ok(format!("{}/proxies/{id}", target_path(target_id)?)),
        None => Ok(format!("{}/proxies", target_path(target_id)?)),
    }
}

fn provider_path(target_id: &str, provider_id: Option<&str>) -> Result<String> {
    match provider_id {
        Some(id) if !is_provider_id(id) => Err(ServiceError::new("Choose a provider.")),
        Some(id) => Ok(format!("{}/providers/{id}", target_path(target_id)?)),
        None => Ok(format!("{}/providers", target_path(target_id)?)),
    }
}

/// Requests with one saved login.
pub(super) struct SessionServer<'a> {
    accounts: &'a Accounts,
    login: SavedLogin,
}

impl<'a> SessionServer<'a> {
    pub(super) fn new(accounts: &'a Accounts, login: SavedLogin) -> Self {
        Self { accounts, login }
    }

    async fn call(&self, call: Call, signal: Option<&CancellationToken>) -> Result<Option<Value>> {
        self.accounts.request(&self.login, call, signal).await
    }

    pub(super) async fn targets(&self, signal: &CancellationToken) -> Result<Vec<Target>> {
        parse_targets(self.call(Call::get("/targets"), Some(signal)).await?)
    }

    /// What New session can choose on the machine: installed coding tools, missing core software,
    /// proxies, and providers.
    pub(super) async fn options(&self, target_id: &str, signal: &CancellationToken) -> Result<Value> {
        let path = format!("{}/session-options", target_path(target_id)?);
        let invalid = "Invalid session creation options.";
        let options: Options = parse(self.call(Call::get(path), Some(signal)).await?, invalid)?;
        let valid = options.tools.len() <= HARNESS_COUNT
            && options.tools.iter().all(|tool| is_harness_id(tool))
            && options.missing.len() <= 32
            && options.missing.iter().all(|label| text(label, 80))
            && options.proxies.len() <= MAX_PROXIES
            && options.proxies.iter().all(|proxy| is_proxy_id(&proxy.id))
            && options.providers.len() <= MAX_PROVIDERS
            && options.providers.iter().all(|provider| {
                is_provider_id(&provider.id)
                    && ProviderApi::ALL.iter().any(|a| a.as_str() == provider.api)
            });
        if !valid {
            return Err(ServiceError::new(invalid));
        }
        let proxies: Vec<Value> = options
            .proxies
            .iter()
            .map(|proxy| json!({ "id": proxy.id, "name": proxy.name.chars().take(80).collect::<String>() }))
            .collect();
        let providers: Vec<Value> = options
            .providers
            .iter()
            .map(|provider| {
                json!({
                    "id": provider.id,
                    "name": provider.name.chars().take(80).collect::<String>(),
                    "api": provider.api,
                    "model": provider.model.as_deref().map(|m| m.chars().take(200).collect::<String>()),
                })
            })
            .collect();
        Ok(json!({
            "tools": options.tools,
            "missing": options.missing,
            "proxies": proxies,
            "providers": providers,
            "brokenTools": options.broken_tools,
            "installations": options.installations,
        }))
    }

    /// Directories on the machine that start with `prefix`.
    pub(super) async fn directories(
        &self,
        target_id: &str,
        prefix: &str,
        signal: &CancellationToken,
    ) -> Result<Value> {
        #[derive(Deserialize)]
        struct Suggestions {
            directories: Vec<String>,
            truncated: bool,
        }
        let path = format!("{}/directories?path={}", target_path(target_id)?, api::encode(prefix));
        let invalid = "Invalid directory suggestions.";
        let found: Suggestions = parse(self.call(Call::get(path), Some(signal)).await?, invalid)?;
        if found.directories.len() > 200 || !found.directories.iter().all(|dir| text(dir, 4096)) {
            return Err(ServiceError::new(invalid));
        }
        Ok(json!({ "directories": found.directories, "truncated": found.truncated }))
    }

    /// Create a session. The server recovers a creation it already made for the same
    /// request id; one it cannot confirm is reported as such, to retry unchanged.
    pub(super) async fn create(
        &self,
        target_id: &str,
        input: &SessionInput,
        request_id: &str,
    ) -> Result<SessionChoice> {
        let path = format!("{}/sessions", target_path(target_id)?);
        let call = Call::post(path).json(json!({ "requestId": request_id, "input": input }));
        let created = self.call(call, None).await.and_then(|value| {
            let created: ListedSession = parse(value, "Invalid created session response.")?;
            match created.valid(target_id) {
                true => Ok(created),
                false => Err(ServiceError::new("Invalid created session response.")),
            }
        });
        match created {
            Ok(created) => Ok(created.choice(&self.login.origin, &self.login.account.id, "")),
            Err(error) if error.status.is_some_and(|status| (400..500).contains(&status) && status != 408) => {
                Err(error)
            }
            Err(_) => Err(ServiceError::new(
                "Creation could not be confirmed. Try again with the same settings to recover the session.",
            )),
        }
    }

    /// Fetch the session and build Edit session's form locally.
    pub(super) async fn form(&self, target_id: &str, session_id: &str) -> Result<SessionForm> {
        let path = session_path(target_id, session_id)?;
        let resp: DesktopSessionResponse =
            parse(self.call(Call::get(path), None).await?, "Invalid session response.")?;
        if resp.session.config.revision > MAX_SAFE_INTEGER as u64
            || !resp
                .conversations
                .keys()
                .chain(resp.remembered.keys())
                .all(|tool| is_harness_id(tool))
        {
            return Err(ServiceError::new("Invalid session response."));
        }
        let baseline = SessionSettings::from_session(&resp.session);
        let form = EditForm::from_settings(&baseline);
        Ok(SessionForm {
            revision: resp.session.config.revision,
            baseline,
            form,
            conversations: resp.conversations,
            remembered: resp.remembered,
        })
    }

    /// Save Edit session's change, computing and validating `SessionUpdate` locally.
    pub(super) async fn save(
        &self,
        target_id: &str,
        session_id: &str,
        editing: &EditingSession,
        change: Change,
    ) -> Result<Saved> {
        let next = match change {
            Change::Form(form) => {
                let settings = form.to_settings()?;
                settings.validate()?;
                settings
            }
            Change::Source(source) => parse_session_source(&source)?,
        };
        let Some(update) = editing.baseline.diff(&next, editing.revision) else {
            let preview = preview_start_command(
                next.tool,
                next.launch.instructions.as_deref(),
                next.launch.model.as_deref(),
                &next.launch.args,
                next.conversation.as_deref(),
            );
            return Ok(Saved {
                name: next.name,
                tool: next.tool.as_str().to_owned(),
                tool_label: next.tool.label().to_owned(),
                root_dir: next.root_dir,
                restart: false,
                command: preview.command,
                working: false,
            });
        };
        update.validate()?;
        let path = session_path(target_id, session_id)?;
        let saved: Saved = parse(
            self.call(Call::new(Method::PATCH, path).json(serde_json::to_value(&update)?), None)
                .await?,
            "Invalid session response.",
        )?;
        match is_harness_id(&saved.tool) && text(&saved.tool_label, 80) {
            true => Ok(saved),
            false => Err(ServiceError::new("Invalid session response.")),
        }
    }

    pub(super) async fn terminate(&self, target_id: &str, session_id: &str) -> Result<()> {
        let path = format!("{}/terminate", session_path(target_id, session_id)?);
        self.call(Call::post(path), None).await.map(drop)
    }

    pub(super) async fn get_session_todo(
        &self,
        target_id: &str,
        session_id: &str,
    ) -> Result<SessionTodo> {
        let path = format!("{}/todo", session_path(target_id, session_id)?);
        let todo: SessionTodo = parse(
            self.call(Call::get(path), None).await?,
            "Invalid session TODO response.",
        )?;
        Ok(todo)
    }

    pub(super) async fn save_session_todo(
        &self,
        target_id: &str,
        session_id: &str,
        input: &SessionTodoInput,
    ) -> Result<SessionTodo> {
        input.validate()?;
        let path = format!("{}/todo", session_path(target_id, session_id)?);
        let call = Call::new(Method::PUT, path).json(serde_json::to_value(input)?);
        let saved: SessionTodo = parse(
            self.call(call, None).await?,
            "Invalid session TODO response.",
        )?;
        Ok(saved)
    }

    /// The machine's proxies, each with its summary, and a new proxy's defaults.
    pub(super) async fn proxies(&self, target_id: &str) -> Result<(Value, Value)> {
        let invalid = "Invalid proxy response.";
        let list: ProxyList =
            parse(self.call(Call::get(proxy_path(target_id, None)?), None).await?, invalid)?;
        let defaults = &list.defaults;
        let valid = list.proxies.len() <= MAX_PROXIES
            && list
                .proxies
                .iter()
                .all(|proxy| proxy.view.valid() && text(&proxy.summary, 1024))
            && defaults.no_proxy.len() <= 64
            && defaults.no_proxy.iter().all(|entry| text(entry, 253))
            && defaults.ports.len() == 2
            && ["http", "socks5"]
                .iter()
                .all(|kind| defaults.ports.get(*kind).is_some_and(|port| *port > 0));
        if !valid {
            return Err(ServiceError::new(invalid));
        }
        Ok((serde_json::to_value(&list.proxies)?, serde_json::to_value(&list.defaults)?))
    }

    /// Add a proxy from the form as typed (validated locally), or change the one with `id`.
    pub(super) async fn save_proxy(
        &self,
        target_id: &str,
        form: Value,
        id: Option<&str>,
    ) -> Result<ProxyView> {
        let path = proxy_path(target_id, id)?;
        let input = parse_proxy_form(form, id.is_some())?;
        let method = if id.is_some() { Method::PUT } else { Method::POST };
        let call = Call::new(method, path).json(serde_json::to_value(&input)?);
        let saved: ProxyView = parse(self.call(call, None).await?, "Invalid proxy response.")?;
        match saved.valid() {
            true => Ok(saved),
            false => Err(ServiceError::new("Invalid proxy response.")),
        }
    }

    pub(super) async fn remove_proxy(&self, target_id: &str, id: &str) -> Result<()> {
        let call = Call::new(Method::DELETE, proxy_path(target_id, Some(id))?);
        self.call(call, None).await.map(drop)
    }

    /// Reach a page through the proxy, as a coding tool would; the server words the result.
    pub(super) async fn test_proxy(&self, target_id: &str, id: &str) -> Result<String> {
        let path = format!("{}/test", proxy_path(target_id, Some(id))?);
        let call = Call::post(path).timeout(PROXY_TEST_TIMEOUT);
        let tested: ProxyTest = parse(self.call(call, None).await?, "Invalid proxy test response.")?;
        match text(&tested.message, 1024) {
            true => Ok(tested.message),
            false => Err(ServiceError::new("Invalid proxy test response.")),
        }
    }

    /// The machine's 3rd-party providers, each with its one-line summary.
    pub(super) async fn providers(&self, target_id: &str) -> Result<Value> {
        let invalid = "Invalid provider response.";
        let list: ProviderList =
            parse(self.call(Call::get(provider_path(target_id, None)?), None).await?, invalid)?;
        let valid = list.providers.len() <= MAX_PROVIDERS
            && list
                .providers
                .iter()
                .all(|provider| provider.view.valid() && text(&provider.summary, 1024));
        if !valid {
            return Err(ServiceError::new(invalid));
        }
        Ok(serde_json::to_value(&list.providers)?)
    }

    /// Add a 3rd-party provider from the form as typed (validated locally), or change the one with `id`.
    pub(super) async fn save_provider(
        &self,
        target_id: &str,
        form: Value,
        id: Option<&str>,
    ) -> Result<ProviderView> {
        let path = provider_path(target_id, id)?;
        let input = parse_provider_form(form, id.is_some())?;
        let method = if id.is_some() { Method::PUT } else { Method::POST };
        let call = Call::new(method, path).json(serde_json::to_value(&input)?);
        let saved: ProviderView = parse(self.call(call, None).await?, "Invalid provider response.")?;
        match saved.valid() {
            true => Ok(saved),
            false => Err(ServiceError::new("Invalid provider response.")),
        }
    }

    pub(super) async fn remove_provider(&self, target_id: &str, id: &str) -> Result<()> {
        let call = Call::new(Method::DELETE, provider_path(target_id, Some(id))?);
        self.call(call, None).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_name_valid_machines_sessions_and_proxies() {
        assert_eq!(target_path("m-1").unwrap(), "/targets/m-1");
        assert_eq!(target_path("").unwrap_err().message, "Choose a machine.");
        assert_eq!(session_path("m", "a/b").unwrap_err().message, "Choose a session.");
        assert_eq!(
            proxy_path("m", Some(&"b".repeat(32))).unwrap(),
            format!("/targets/m/proxies/{}", "b".repeat(32))
        );
        assert_eq!(proxy_path("m", Some("B")).unwrap_err().message, "Choose a proxy.");
    }

    #[test]
    fn a_fork_names_its_session_and_branch_only_when_given() {
        let form: NewForm = serde_json::from_value(json!({
            "name": " A ", "tool": "codex", "rootDir": "~/a",
            "draft": {
                "instructions": "", "model": "", "mode": "", "servers": "", "args": "",
                "env": [{ "name": "K", "value": "V" }], "proxy": "",
            },
            "fork": {"pane": 3, "branch": ""},
        }))
        .unwrap();
        assert_eq!(form.fork.as_ref().map(|fork| fork.pane), Some(3));
        let plain = form.to_input(None).unwrap();
        assert_eq!(plain.name, "A");
        assert_eq!(plain.create_directory, Some(false));
        assert!(plain.fork.is_none());
        let src_uuid = "550e8400-e29b-41d4-a716-446655440000".to_string();
        assert_eq!(
            form.to_input(Some((src_uuid.clone(), String::new()))).unwrap().fork,
            Some(ForkInput { session: src_uuid.clone(), branch: None })
        );
        assert_eq!(
            form.to_input(Some((src_uuid.clone(), "b".into()))).unwrap().fork,
            Some(ForkInput { session: src_uuid, branch: Some("b".into()) })
        );
    }

    #[test]
    fn proxies_are_checked() {
        let view = json!({
            "id": "b".repeat(32), "name": "Office", "type": "http", "host": "proxy.example.com", "port": 8443,
            "username": null, "tls": true, "skipTlsVerify": false, "noProxy": ["localhost"], "hasPassword": true,
        });
        assert!(serde_json::from_value::<ProxyView>(view.clone()).unwrap().valid());
        let mut no_username = view.clone();
        no_username.as_object_mut().unwrap().remove("username");
        assert!(serde_json::from_value::<ProxyView>(no_username).is_err());
        let mut ftp = view;
        ftp["type"] = json!("ftp");
        assert!(!serde_json::from_value::<ProxyView>(ftp).unwrap().valid());
    }
}

//! One saved login's session and proxy requests. The session
//! and proxy forms run on the server, with the web's own code: Desktop sends the
//! fields as typed and shows what the server answers. Every request goes through
//! the account's checks; a form never chooses a credential.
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
    types::{HARNESS_IDS, is_harness_id},
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use tokio_util::sync::CancellationToken;

/// The most proxies a machine defines (`maxProxies`).
const MAX_PROXIES: usize = 32;
/// The most 3rd-party providers a machine defines (`maxProviders`).
const MAX_PROVIDERS: usize = 32;
const PROVIDER_APIS: &[&str] = &["anthropic", "openai-responses", "openai-completions", "gemini"];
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

/// Whether messages to the session are delivered as they come or held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Delivery {
    Auto,
    Manual,
}

/// Edit session's form (`EditForm`), as typed or as the server fills it in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EditForm {
    pub(super) name: String,
    tool: String,
    root_dir: String,
    /// The conversation to resume, or empty for a new one.
    conversation: String,
    delivery: Delivery,
    draft: Draft,
}

impl EditForm {
    fn valid(&self) -> bool {
        is_harness_id(&self.tool)
    }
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
    /// The form as the server takes it, a fork naming its session.
    pub(super) fn request(&self, fork: Option<(String, String)>) -> Value {
        let mut form = json!({
            "name": self.name,
            "tool": self.tool,
            "rootDir": self.root_dir,
            "createDirectory": self.create_directory,
            "draft": self.draft,
        });
        if let Some((session, branch)) = fork {
            form["fork"] = json!({ "session": session });
            if !branch.is_empty() {
                form["fork"]["branch"] = json!(branch);
            }
        }
        form
    }
}

/// Edit session's settings of a session, and the revision a save changes.
#[derive(Debug, Deserialize)]
pub(super) struct SessionForm {
    pub(super) revision: u64,
    pub(super) form: EditForm,
    /// The conversation each coding tool would resume, for when the form switches tool.
    pub(super) conversations: BTreeMap<String, String>,
    /// Every conversation each tool has had in the session, newest first.
    pub(super) remembered: BTreeMap<String, Vec<String>>,
}

impl SessionForm {
    fn valid(&self) -> bool {
        self.revision <= MAX_SAFE_INTEGER as u64
            && self.form.valid()
            && self.conversations.keys().chain(self.remembered.keys()).all(|tool| is_harness_id(tool))
    }
}

/// A saved session (contract 4): what the restart question shows.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Saved {
    pub(super) name: String,
    pub(super) tool: String,
    pub(super) tool_label: String,
    pub(super) root_dir: String,
    /// A running session would start differently now.
    pub(super) restart: bool,
    pub(super) command: String,
    pub(super) working: bool,
}

/// What Edit session saves: the form, or Edit source's document.
pub(super) enum Change {
    Form(EditForm),
    Source(String),
}

#[derive(Debug, Deserialize)]
pub(super) struct StartCommand {
    pub(super) command: String,
    pub(super) note: String,
}

#[derive(Debug, Deserialize)]
struct Source {
    source: String,
}

#[derive(Debug, Deserialize)]
struct ReadSource {
    form: EditForm,
}

#[derive(Debug, Deserialize)]
struct Options {
    tools: Vec<String>,
    missing: Vec<String>,
    proxies: Vec<ProxyChoice>,
    #[serde(default)]
    providers: Vec<ProviderChoice>,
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
}

/// A proxy as the server shows it (`ProxyView`): whether it has a password, never
/// the password.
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
        valid_proxy_id(&self.id)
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
    /// How the list describes it, as the web words it.
    summary: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyDefaults {
    /// Hosts a new proxy leaves alone.
    no_proxy: Vec<String>,
    /// The port each type usually listens on.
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

/// How sessions and clients name a proxy or provider: 32 lowercase hex digits.
pub(super) fn valid_proxy_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
        valid_proxy_id(&self.id)
            && text(&self.name, 80)
            && PROVIDER_APIS.contains(&self.api.as_str())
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
        Some(id) if !valid_proxy_id(id) => Err(ServiceError::new("Choose a proxy.")),
        Some(id) => Ok(format!("{}/proxies/{id}", target_path(target_id)?)),
        None => Ok(format!("{}/proxies", target_path(target_id)?)),
    }
}

fn provider_path(target_id: &str, provider_id: Option<&str>) -> Result<String> {
    match provider_id {
        Some(id) if !valid_proxy_id(id) => Err(ServiceError::new("Choose a provider.")),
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

    /// What New session can choose on the machine: installed coding tools, the
    /// software it lacks, by name, and its proxies.
    pub(super) async fn options(&self, target_id: &str, signal: &CancellationToken) -> Result<Value> {
        let path = format!("{}/session-options", target_path(target_id)?);
        let invalid = "Invalid session creation options.";
        let options: Options = parse(self.call(Call::get(path), Some(signal)).await?, invalid)?;
        let valid = options.tools.len() <= HARNESS_IDS.len()
            && options.tools.iter().all(|tool| is_harness_id(tool))
            && options.missing.len() <= 32
            && options.missing.iter().all(|label| text(label, 80))
            && options.proxies.len() <= MAX_PROXIES
            && options.proxies.iter().all(|proxy| valid_proxy_id(&proxy.id))
            && options.providers.len() <= MAX_PROVIDERS
            && options
                .providers
                .iter()
                .all(|provider| valid_proxy_id(&provider.id) && PROVIDER_APIS.contains(&provider.api.as_str()));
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
                })
            })
            .collect();
        Ok(json!({ "tools": options.tools, "missing": options.missing, "proxies": proxies, "providers": providers }))
    }

    /// Directories on the machine that start with `prefix`.
    pub(super) async fn directories(&self, target_id: &str, prefix: &str, signal: &CancellationToken) -> Result<Value> {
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
    pub(super) async fn create(&self, target_id: &str, form: Value, request_id: &str) -> Result<SessionChoice> {
        let path = format!("{}/sessions", target_path(target_id)?);
        let call = Call::post(path).json(json!({ "requestId": request_id, "form": form }));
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

    /// Edit session's form for the session.
    pub(super) async fn form(&self, target_id: &str, session_id: &str) -> Result<SessionForm> {
        let path = format!("{}/form", session_path(target_id, session_id)?);
        let form: SessionForm = parse(self.call(Call::get(path), None).await?, "Invalid session response.")?;
        match form.valid() {
            true => Ok(form),
            false => Err(ServiceError::new("Invalid session response.")),
        }
    }

    /// Save Edit session's change, against the revision the form loaded.
    pub(super) async fn save(&self, target_id: &str, session_id: &str, revision: u64, change: Change) -> Result<Saved> {
        let path = session_path(target_id, session_id)?;
        let body = match change {
            Change::Form(form) => json!({ "revision": revision, "form": form }),
            Change::Source(source) => json!({ "revision": revision, "source": source }),
        };
        let saved: Saved =
            parse(self.call(Call::new(Method::PATCH, path).json(body), None).await?, "Invalid session response.")?;
        match is_harness_id(&saved.tool) && text(&saved.tool_label, 80) {
            true => Ok(saved),
            false => Err(ServiceError::new("Invalid session response.")),
        }
    }

    pub(super) async fn terminate(&self, target_id: &str, session_id: &str) -> Result<()> {
        let path = format!("{}/terminate", session_path(target_id, session_id)?);
        self.call(Call::post(path), None).await.map(drop)
    }

    /// The command a session's next start runs, with a note on what it resumes.
    pub(super) async fn start_command(&self, tool: &str, conversation: &str, draft: Value) -> Result<StartCommand> {
        let body = json!({ "tool": tool, "conversation": conversation, "draft": draft });
        let call = Call::post("/session-form/start-command").json(body);
        parse(self.call(call, None).await?, "Invalid session settings response.")
    }

    /// Edit source's document for the form.
    pub(super) async fn source(&self, form: &EditForm) -> Result<String> {
        let call = Call::post("/session-form/source").json(json!({ "form": form }));
        let source: Source = parse(self.call(call, None).await?, "Invalid session settings response.")?;
        Ok(source.source)
    }

    /// Edit source's document read back into the form.
    pub(super) async fn read_source(&self, source: &str) -> Result<EditForm> {
        let call = Call::post("/session-form/read").json(json!({ "source": source }));
        let read: ReadSource = parse(self.call(call, None).await?, "Invalid session settings response.")?;
        match read.form.valid() {
            true => Ok(read.form),
            false => Err(ServiceError::new("Invalid session settings response.")),
        }
    }

    /// The machine's proxies, each with its summary, and a new proxy's defaults.
    pub(super) async fn proxies(&self, target_id: &str) -> Result<(Value, Value)> {
        let invalid = "Invalid proxy response.";
        let list: ProxyList = parse(self.call(Call::get(proxy_path(target_id, None)?), None).await?, invalid)?;
        let defaults = &list.defaults;
        let valid = list.proxies.len() <= MAX_PROXIES
            && list.proxies.iter().all(|proxy| proxy.view.valid() && text(&proxy.summary, 1024))
            && defaults.no_proxy.len() <= 64
            && defaults.no_proxy.iter().all(|entry| text(entry, 253))
            && defaults.ports.len() == 2
            && ["http", "socks5"].iter().all(|kind| defaults.ports.get(*kind).is_some_and(|port| *port > 0));
        if !valid {
            return Err(ServiceError::new(invalid));
        }
        Ok((serde_json::to_value(&list.proxies)?, serde_json::to_value(&list.defaults)?))
    }

    /// Add a proxy from the form as typed, or change the one with `id`.
    pub(super) async fn save_proxy(&self, target_id: &str, form: Value, id: Option<&str>) -> Result<ProxyView> {
        let method = if id.is_some() { Method::PUT } else { Method::POST };
        let call = Call::new(method, proxy_path(target_id, id)?).json(json!({ "form": form }));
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
        let list: ProviderList = parse(self.call(Call::get(provider_path(target_id, None)?), None).await?, invalid)?;
        let valid = list.providers.len() <= MAX_PROVIDERS
            && list.providers.iter().all(|provider| provider.view.valid() && text(&provider.summary, 1024));
        if !valid {
            return Err(ServiceError::new(invalid));
        }
        Ok(serde_json::to_value(&list.providers)?)
    }

    /// Add a 3rd-party provider from the form as typed, or change the one with `id`.
    pub(super) async fn save_provider(&self, target_id: &str, form: Value, id: Option<&str>) -> Result<ProviderView> {
        let method = if id.is_some() { Method::PUT } else { Method::POST };
        let call = Call::new(method, provider_path(target_id, id)?).json(json!({ "form": form }));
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
        assert_eq!(proxy_path("m", Some(&"b".repeat(32))).unwrap(), format!("/targets/m/proxies/{}", "b".repeat(32)));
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
        let plain = form.request(None);
        assert_eq!(plain["name"], " A ", "the server trims the fields");
        assert_eq!(plain["createDirectory"], false);
        assert_eq!(plain.get("fork"), None);
        assert_eq!(form.request(Some(("s".into(), String::new())))["fork"], json!({"session":"s"}));
        assert_eq!(form.request(Some(("s".into(), "b".into())))["fork"], json!({"session":"s","branch":"b"}));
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

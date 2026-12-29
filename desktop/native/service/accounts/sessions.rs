//! One saved login's session, proxy, and provider requests.
//!
//! All form validation, start-command preview, JSON source formatting/parsing,
//! and diff computation run locally in Rust via `outpost-protocol`, talking
//! directly to `outpost-server`'s typed `/api/desktop/*` endpoints.
use outpost_client::workspace::Workspace;
use super::{
    Accounts,
    api::Call,
    auth::SessionChoice,
    catalogue::{Target, parse_targets},
};
use crate::service::{
    ServiceError,
    error::Result,
};
use outpost_protocol::{
    harness::{HarnessId, StartCommandPreview, preview_start_command},
    session::{
        DeliveryMode, ForkInput, LaunchSettings, McpServer, SessionInput, SessionSettings,
        SessionTodo, SessionTodoInput, format_context_window, parse_opt_context_window,
        parse_opt_reasoning_effort,
    },
    template::{SessionTemplate, SessionTemplateInput},
};
use outpost_client::creation;
#[cfg(test)]
use outpost_client::creation::target_path;
use outpost_client::session::{self, RemoteSession, Saved, parse_session_source};
use outpost_client::profiles::ProfileHost;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use tokio_util::sync::CancellationToken;

/// A form's launch settings as typed (`LaunchDraftValues`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Draft {
    instructions: String,
    model: String,
    #[serde(default)]
    context_window: String,
    #[serde(default)]
    reasoning_effort: String,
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
            context_window: launch
                .context_window
                .map(format_context_window)
                .unwrap_or_default(),
            reasoning_effort: launch.reasoning_effort.clone().unwrap_or_default(),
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
        let context_window = parse_opt_context_window(&self.context_window)?;
        let reasoning_effort = parse_opt_reasoning_effort(&self.reasoning_effort)?;
        Ok(LaunchSettings {
            instructions: opt(&self.instructions),
            model: opt(&self.model),
            context_window,
            reasoning_effort,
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
        let input = creation::session_input(
            self.name.trim().to_owned(), self.root_dir.trim().to_owned(), tool, launch, self.create_directory,
            fork.map(|(session, branch)| ForkInput {
                session,
                branch: (!branch.is_empty()).then_some(branch),
            }),
        );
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
    context_window: Option<u64>,
    reasoning_effort: Option<&str>,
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
        context_window,
        reasoning_effort.and_then(non_empty),
        args,
        non_empty(conversation),
    )
}

/// Format an EditForm into pretty JSON source locally (matching the web's Edit source).
pub(super) fn local_session_source(form: &EditForm) -> Result<String> {
    let settings = form.to_settings()?;
    Ok(serde_json::to_string_pretty(&settings)?)
}

/// Parse and validate JSON source back into an `EditForm` locally.
pub(super) fn local_read_source(source: &str) -> Result<EditForm> {
    let settings = parse_session_source(source)?;
    Ok(EditForm::from_settings(&settings))
}

/// Requests with one saved login.
pub(super) struct SessionServer<'a> {
    accounts: &'a Accounts,
    login: Workspace,
}

impl ProfileHost for SessionServer<'_> {
    async fn send_profile(&self, call: Call) -> Result<Option<Value>> {
        self.call(call,None).await
    }
}

impl<'a> SessionServer<'a> {
    pub(super) fn new(accounts: &'a Accounts, login: Workspace) -> Self {
        Self { accounts, login }
    }

    pub(super) fn login(&self) -> &Workspace {
        &self.login
    }

    pub(super) async fn details(&self, target_id: &str, session_id: &str) -> Result<session::Details> {
        let remote = RemoteSession::new(target_id, session_id)?;
        session::details(self.call(remote.get(), None).await?)
    }

    async fn call(&self, call: Call, signal: Option<&CancellationToken>) -> Result<Option<Value>> {
        self.accounts.request(&self.login, call, signal).await
    }

    pub(super) async fn targets(&self, signal: &CancellationToken) -> Result<Vec<Target>> {
        parse_targets(self.call(Call::get("/targets"), Some(signal)).await?)
    }

    pub(super) async fn templates(&self, signal: &CancellationToken) -> Result<Vec<SessionTemplate>> {
        creation::parse_templates(self.call(creation::templates_call(), Some(signal)).await?)
    }

    pub(super) async fn save_template(&self, input: &SessionTemplateInput) -> Result<SessionTemplate> {
        let call = creation::save_template_call(input)?;
        creation::parse_template(self.call(call, None).await?)
    }

    /// What New session can choose on the machine: installed coding tools, missing core software,
    /// proxies, and providers.
    pub(super) async fn options(&self, target_id: &str, signal: &CancellationToken) -> Result<Value> {
        let call = creation::options_call(target_id)?;
        Ok(creation::parse_options(self.call(call, Some(signal)).await?)?.into_value())
    }

    /// Directories on the machine that start with `prefix`.
    pub(super) async fn directories(
        &self,
        target_id: &str,
        prefix: &str,
        signal: &CancellationToken,
    ) -> Result<Value> {
        let call = session::directories_call(target_id, prefix)?;
        Ok(serde_json::to_value(session::directories(self.call(call, Some(signal)).await?)?)?)
    }

    /// Create a session. The server recovers a creation it already made for the same
    /// request id; one it cannot confirm is reported as such, to retry unchanged.
    pub(super) async fn create(
        &self,
        target_id: &str,
        input: &SessionInput,
        request_id: &str,
    ) -> Result<SessionChoice> {
        let call = creation::create_call(target_id, input, request_id)?;
        let session = creation::created(target_id, self.call(call, None).await)?;
        Ok(session.choice(&self.login.key, &self.login.credential.account.id, ""))
    }

    /// Fetch the session and build Edit session's form locally.
    pub(super) async fn form(&self, target_id: &str, session_id: &str) -> Result<SessionForm> {
        let remote = RemoteSession::new(target_id, session_id)?;
        let resp = session::details(self.call(remote.get(), None).await?)?;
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
                next.launch.context_window,
                next.launch.reasoning_effort.as_deref(),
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
        let call = RemoteSession::new(target_id, session_id)?.update(&update)?;
        session::saved(self.call(call, None).await?)
    }

    pub(super) async fn terminate(&self, target_id: &str, session_id: &str) -> Result<()> {
        let call = RemoteSession::new(target_id, session_id)?.terminate();
        self.call(call, None).await.map(drop)
    }

    pub(super) async fn get_session_todo(
        &self,
        target_id: &str,
        session_id: &str,
    ) -> Result<SessionTodo> {
        let call = RemoteSession::new(target_id, session_id)?.todo();
        session::todo(self.call(call, None).await?)
    }

    pub(super) async fn save_session_todo(
        &self,
        target_id: &str,
        session_id: &str,
        input: &SessionTodoInput,
    ) -> Result<SessionTodo> {
        let call = RemoteSession::new(target_id, session_id)?.save_todo(input)?;
        session::todo(self.call(call, None).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_name_valid_machines_sessions_and_proxies() {
        assert_eq!(target_path("m-1").unwrap(), "/targets/m-1");
        assert_eq!(target_path("").unwrap_err().message, "Choose a machine.");
        assert_eq!(RemoteSession::new("m", "a/b").unwrap_err().message, "Choose a session.");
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
    fn draft_parses_formats_and_validates_context_window() {
        let form: NewForm = serde_json::from_value(json!({
            "name": "ctx", "tool": "codex", "rootDir": "~/a",
            "draft": {
                "instructions": "", "model": "o3", "contextWindow": "500K", "mode": "",
                "servers": "", "args": "", "env": [], "proxy": "", "provider": "",
            },
            "fork": null,
        }))
        .unwrap();
        let input = form.to_input(None).unwrap();
        assert_eq!(input.context_window, Some(500_000));

        let round_tripped = Draft::from_launch(&input.to_launch());
        assert_eq!(round_tripped.context_window, "500k");

        let invalid: NewForm = serde_json::from_value(json!({
            "name": "ctx", "tool": "codex", "rootDir": "~/a",
            "draft": {
                "instructions": "", "model": "", "contextWindow": "500", "mode": "",
                "servers": "", "args": "", "env": [], "proxy": "", "provider": "",
            },
            "fork": null,
        }))
        .unwrap();
        let err = invalid.to_input(None).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("contextWindow"));
    }

    #[test]
    fn draft_parses_normalizes_and_validates_reasoning_effort() {
        let form: NewForm = serde_json::from_value(json!({
            "name": "eff", "tool": "claude", "rootDir": "~/a",
            "draft": {
                "instructions": "", "model": "opus", "contextWindow": "", "reasoningEffort": " XHigh ", "mode": "",
                "servers": "", "args": "", "env": [], "proxy": "", "provider": "",
            },
            "fork": null,
        }))
        .unwrap();
        let input = form.to_input(None).unwrap();
        assert_eq!(input.reasoning_effort.as_deref(), Some("xhigh"));

        let round_tripped = Draft::from_launch(&input.to_launch());
        assert_eq!(round_tripped.reasoning_effort, "xhigh");

        let invalid: NewForm = serde_json::from_value(json!({
            "name": "eff", "tool": "claude", "rootDir": "~/a",
            "draft": {
                "instructions": "", "model": "", "contextWindow": "", "reasoningEffort": "very high", "mode": "",
                "servers": "", "args": "", "env": [], "proxy": "", "provider": "",
            },
            "fork": null,
        }))
        .unwrap();
        let err = invalid.to_input(None).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("reasoningEffort"));
    }
}

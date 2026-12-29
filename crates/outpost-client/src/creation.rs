//! Requests shared by the full Desktop form and the compact phone form.
use crate::{
    api::Call,
    auth::{ListedSession, parse, text, valid_id},
    error::{Result, ServiceError},
    types::{HARNESS_COUNT, is_harness_id},
};
use outpost_protocol::{
    harness::HarnessId,
    provider::{MAX_PROVIDERS, ProviderApi, is_provider_id},
    proxy::{MAX_PROXIES, is_proxy_id},
    session::{ForkInput, LaunchSettings, SessionInput},
    template::{MAX_TEMPLATES, SessionTemplate, SessionTemplateInput},
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub tools: Vec<String>,
    pub missing: Vec<String>,
    pub proxies: Vec<ProxyChoice>,
    #[serde(default)]
    pub providers: Vec<ProviderChoice>,
    #[serde(default)]
    broken_tools: Vec<Value>,
    #[serde(default)]
    installations: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub struct ProxyChoice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct ProviderChoice {
    pub id: String,
    pub name: String,
    pub api: String,
    #[serde(default)]
    pub model: Option<String>,
}

pub fn target_path(target_id: &str) -> Result<String> {
    if !valid_id(target_id) {
        return Err(ServiceError::new("Choose a machine."));
    }
    Ok(format!("/targets/{target_id}"))
}

pub fn options_call(target_id: &str) -> Result<Call> {
    Ok(Call::get(format!(
        "{}/session-options",
        target_path(target_id)?
    )))
}

pub fn parse_options(value: Option<Value>) -> Result<Options> {
    let invalid = "Invalid session creation options.";
    let options: Options = parse(value, invalid)?;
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
    Ok(options)
}

impl Options {
    pub fn into_value(self) -> Value {
        let proxies: Vec<Value> = self
            .proxies
            .iter()
            .map(|proxy| json!({ "id": proxy.id, "name": proxy.name.chars().take(80).collect::<String>() }))
            .collect();
        let providers: Vec<Value> = self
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
        json!({
            "tools": self.tools,
            "missing": self.missing,
            "proxies": proxies,
            "providers": providers,
            "brokenTools": self.broken_tools,
            "installations": self.installations,
        })
    }
}
/// Preserve machine-specific launch settings through creation and fork.
pub fn session_input(
    name: String,
    root_dir: String,
    tool: HarnessId,
    launch: LaunchSettings,
    create_directory: bool,
    fork: Option<ForkInput>,
) -> SessionInput {
    SessionInput {
        name,
        root_dir,
        tool,
        create_directory: Some(create_directory),
        instructions: launch.instructions,
        model: launch.model,
        context_window: launch.context_window,
        reasoning_effort: launch.reasoning_effort,
        mode: launch.mode,
        mcp_servers: (!launch.mcp_servers.is_empty()).then_some(launch.mcp_servers),
        args: (!launch.args.is_empty()).then_some(launch.args),
        env: (!launch.env.is_empty()).then_some(launch.env),
        proxy: launch.proxy,
        provider: launch.provider,
        fork,
    }
}

pub fn create_call(target_id: &str, input: &SessionInput, request_id: &str) -> Result<Call> {
    input.validate()?;
    let path = format!("{}/sessions", target_path(target_id)?);
    Ok(Call::post(path).json(json!({"requestId":request_id,"input":input})))
}

#[derive(Debug, Deserialize)]
struct TemplatesEnvelope {
    templates: Vec<SessionTemplate>,
}

pub fn templates_call() -> Call {
    Call::get("/templates")
}

pub fn parse_templates(value: Option<Value>) -> Result<Vec<SessionTemplate>> {
    let invalid = "Invalid session templates response.";
    let env: TemplatesEnvelope = parse(value, invalid)?;
    if env.templates.len() > MAX_TEMPLATES {
        return Err(ServiceError::new(invalid));
    }
    Ok(env.templates)
}

pub fn save_template_call(input: &SessionTemplateInput) -> Result<Call> {
    let norm = input.normalized()?;
    let body = serde_json::to_value(norm)?;
    Ok(Call::post("/templates").json(body))
}

pub fn parse_template(value: Option<Value>) -> Result<SessionTemplate> {
    parse(value, "Invalid saved template response.")
}

pub fn created(target_id: &str, response: Result<Option<Value>>) -> Result<ListedSession> {
    let created = response.and_then(|value| {
        let created: ListedSession = parse(value, "Invalid created session response.")?;
        match created.valid(target_id) {
            true => Ok(created),
            false => Err(ServiceError::new("Invalid created session response.")),
        }
    });
    match created {
        Ok(created) => Ok(created),
        Err(error)
            if error
                .status
                .is_some_and(|status| (400..500).contains(&status) && status != 408) =>
        {
            Err(error)
        }
        Err(_) => Err(ServiceError::new(
            "Creation could not be confirmed. Try again with the same settings to recover the session.",
        )),
    }
}

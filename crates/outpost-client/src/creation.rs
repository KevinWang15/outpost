//! Requests shared by the full Desktop form and the compact phone form.
use crate::{
    api::Call,
    auth::{ListedSession, parse, text, valid_id},
    error::{Result, ServiceError},
    types::{HARNESS_COUNT, is_harness_id},
};
use outpost_protocol::{
    provider::{MAX_PROVIDERS, ProviderApi, is_provider_id},
    proxy::{MAX_PROXIES, is_proxy_id},
    session::SessionInput,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub tools: Vec<String>,
    pub missing: Vec<String>,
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
pub fn create_call(target_id: &str, input: &SessionInput, request_id: &str) -> Result<Call> {
    input.validate()?;
    let path = format!("{}/sessions", target_path(target_id)?);
    Ok(Call::post(path).json(json!({"requestId":request_id,"input":input})))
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

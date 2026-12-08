//! 3rd-party model providers stored per machine (API keys stay owner-only on the machine).

use crate::error::ValidationError;
use crate::harness::HarnessId;
use crate::validate::{is_hex_lower, is_plain_text, is_valid_http_url, is_valid_name};
use serde::{Deserialize, Serialize};

pub const MAX_PROVIDERS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub enum ProviderApi {
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    #[serde(rename = "openai-completions")]
    OpenAiCompletions,
    #[serde(rename = "gemini")]
    Gemini,
}

impl ProviderApi {
    pub const ALL: [Self; 4] = [
        Self::Anthropic,
        Self::OpenAiResponses,
        Self::OpenAiCompletions,
        Self::Gemini,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic (Messages)",
            Self::OpenAiResponses => "OpenAI (Responses)",
            Self::OpenAiCompletions => "OpenAI (Chat Completions)",
            Self::Gemini => "Google Gemini",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAiResponses => "openai-responses",
            Self::OpenAiCompletions => "openai-completions",
            Self::Gemini => "gemini",
        }
    }
}

pub fn is_provider_id(id: &str) -> bool {
    is_hex_lower(id, 32)
}

pub fn harness_provider_apis(tool: HarnessId) -> &'static [ProviderApi] {
    tool.definition().provider_apis.as_slice()
}

pub fn provider_supports_tool(api: ProviderApi, tool: HarnessId) -> bool {
    harness_provider_apis(tool).contains(&api)
}

fn list_labels(apis: &[ProviderApi]) -> String {
    let names: Vec<&str> = apis.iter().map(|a| a.label()).collect();
    match names.as_slice() {
        [] => String::new(),
        [only] => (*only).to_string(),
        [a, b] => format!("{a} or {b}"),
        [head @ .., last] => format!("{}, or {last}", head.join(", ")),
    }
}

pub fn tool_provider_hint(tool: HarnessId) -> String {
    format!("{} uses {}.", tool.label(), list_labels(harness_provider_apis(tool)))
}

pub fn provider_compatibility_warning(api: ProviderApi, tool: HarnessId) -> Option<String> {
    if provider_supports_tool(api, tool) {
        None
    } else {
        Some(format!(
            "{} uses {}, not {}.",
            tool.label(),
            list_labels(harness_provider_apis(tool)),
            api.label()
        ))
    }
}

/// Provider as listed in session pickers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderChoice {
    pub id: String,
    pub name: String,
    pub api: ProviderApi,
}

/// Provider as stored on the machine (includes secret `api_key`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub api: ProviderApi,
    pub base_url: String,
    pub model: Option<String>,
    pub skip_tls_verify: bool,
    pub api_key: String,
}

impl Provider {
    pub fn to_view(&self) -> ProviderView {
        ProviderView {
            id: self.id.clone(),
            name: self.name.clone(),
            api: self.api,
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            skip_tls_verify: self.skip_tls_verify,
            has_api_key: !self.api_key.is_empty(),
        }
    }

    pub fn to_choice(&self) -> ProviderChoice {
        ProviderChoice { id: self.id.clone(), name: self.name.clone(), api: self.api }
    }
}

/// Provider as seen by clients (never exposes `api_key`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderView {
    pub id: String,
    pub name: String,
    pub api: ProviderApi,
    pub base_url: String,
    pub model: Option<String>,
    pub skip_tls_verify: bool,
    pub has_api_key: bool,
}

impl ProviderView {
    pub fn summary(&self) -> String {
        let mut parts = vec![self.api.label().to_string(), self.base_url.clone()];
        if let Some(ref model) = self.model {
            parts.push(format!("model {model}"));
        }
        if self.skip_tls_verify {
            parts.push("skip TLS".to_string());
        }
        parts.join(" · ")
    }
}

/// Request payload for creating or updating a provider (`api_key: None` on edit keeps stored token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderInput {
    pub name: String,
    pub api: ProviderApi,
    pub base_url: String,
    pub model: Option<String>,
    pub skip_tls_verify: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

impl ProviderInput {
    pub fn validate(&self, editing: bool) -> Result<(), ValidationError> {
        if !is_valid_name(&self.name) {
            return Err(ValidationError::new("Enter a name of up to 80 characters."));
        }
        if !is_valid_http_url(&self.base_url, 2048) {
            return Err(ValidationError::new("Enter a valid http:// or https:// base URL."));
        }
        if let Some(ref model) = self.model
            && !is_plain_text(model, 200)
        {
            return Err(ValidationError::new(
                "Model IDs are up to 200 characters, without control characters.",
            ));
        }
        match &self.api_key {
            Some(key) if !is_plain_text(key, 4096) => {
                return Err(ValidationError::new(
                    "Enter an API token of up to 4,096 characters, without control characters.",
                ));
            }
            None if !editing => {
                return Err(ValidationError::new("Enter an API token."));
            }
            _ => {}
        }
        Ok(())
    }
}

//! Server-scoped remote proxy and model provider requests. The host
//! supplies the authenticated HTTP transport, never a local process.
use crate::{
    ServiceError,
    api::Call,
    auth::{parse, text},
    creation::target_path,
    error::Result,
};
use outpost_protocol::{
    provider::{MAX_PROVIDERS, ProviderApi, ProviderInput, is_provider_id},
    proxy::{MAX_PROXIES, ProxyInput, ProxyType, is_proxy_id},
    validate::Patch,
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};
/// A machine allows a proxy test 30 seconds, and the server 45.
const PROXY_TEST_TIMEOUT: Duration = Duration::from_secs(50);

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

/// A proxy as the server shows it (`ProxyView`): never its password.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyView {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub host: String,
    pub port: i64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub username: Option<String>,
    pub tls: bool,
    pub skip_tls_verify: bool,
    pub no_proxy: Vec<String>,
    pub has_password: bool,
}

impl ProxyView {
    fn valid(&self) -> bool {
        is_proxy_id(&self.id)
            && text(&self.name, 80)
            && ["http", "socks5"].contains(&self.kind.as_str())
            && text(&self.host, 253)
            && self
                .username
                .as_deref()
                .is_none_or(|username| text(username, 255))
            && self.no_proxy.len() <= 64
            && self.no_proxy.iter().all(|entry| text(entry, 253))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ListedProxy {
    #[serde(flatten)]
    pub view: ProxyView,
    pub summary: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyDefaults {
    pub no_proxy: Vec<String>,
    pub ports: BTreeMap<String, u16>,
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
pub struct ProviderView {
    pub id: String,
    pub name: String,
    pub api: String,
    pub base_url: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub model: Option<String>,
    #[serde(default)]
    pub skip_tls_verify: bool,
    pub has_api_key: bool,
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
pub struct ListedProvider {
    #[serde(flatten)]
    pub view: ProviderView,
    pub summary: String,
}

#[derive(Debug, Deserialize)]
struct ProviderList {
    providers: Vec<ListedProvider>,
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

pub trait ProfileHost: Sync {
    fn send_profile(&self, call: Call) -> impl Future<Output = Result<Option<Value>>> + Send;
    fn profiles(&self) -> Profiles<'_, Self>
    where
        Self: Sized,
    {
        Profiles(self)
    }
}
pub struct Profiles<'a, H>(&'a H);
impl<H: ProfileHost> Profiles<'_, H> {
    /// The machine's proxies, each with its summary, and a new proxy's defaults.
    pub async fn proxies(&self, target_id: &str) -> Result<(Vec<ListedProxy>, ProxyDefaults)> {
        let invalid = "Invalid proxy response.";
        let list: ProxyList = parse(
            self.0
                .send_profile(Call::get(proxy_path(target_id, None)?))
                .await?,
            invalid,
        )?;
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
        Ok((list.proxies, list.defaults))
    }

    /// Add a proxy from the form as typed (validated locally), or change the one with `id`.
    pub async fn save_proxy(
        &self,
        target_id: &str,
        form: Value,
        id: Option<&str>,
    ) -> Result<ProxyView> {
        let path = proxy_path(target_id, id)?;
        let input = parse_proxy_form(form, id.is_some())?;
        let method = if id.is_some() {
            Method::PUT
        } else {
            Method::POST
        };
        let call = Call::new(method, path).json(serde_json::to_value(&input)?);
        let saved: ProxyView = parse(self.0.send_profile(call).await?, "Invalid proxy response.")?;
        match saved.valid() {
            true => Ok(saved),
            false => Err(ServiceError::new("Invalid proxy response.")),
        }
    }

    pub async fn remove_proxy(&self, target_id: &str, id: &str) -> Result<()> {
        let call = Call::new(Method::DELETE, proxy_path(target_id, Some(id))?);
        self.0.send_profile(call).await.map(drop)
    }

    /// Reach a page through the proxy, as a coding tool would; the server words the result.
    pub async fn test_proxy(&self, target_id: &str, id: &str) -> Result<String> {
        let path = format!("{}/test", proxy_path(target_id, Some(id))?);
        let call = Call::post(path).timeout(PROXY_TEST_TIMEOUT);
        let tested: ProxyTest = parse(
            self.0.send_profile(call).await?,
            "Invalid proxy test response.",
        )?;
        match text(&tested.message, 1024) {
            true => Ok(tested.message),
            false => Err(ServiceError::new("Invalid proxy test response.")),
        }
    }

    /// The machine's 3rd-party providers, each with its one-line summary.
    pub async fn providers(&self, target_id: &str) -> Result<Vec<ListedProvider>> {
        let invalid = "Invalid provider response.";
        let list: ProviderList = parse(
            self.0
                .send_profile(Call::get(provider_path(target_id, None)?))
                .await?,
            invalid,
        )?;
        let valid = list.providers.len() <= MAX_PROVIDERS
            && list
                .providers
                .iter()
                .all(|provider| provider.view.valid() && text(&provider.summary, 1024));
        if !valid {
            return Err(ServiceError::new(invalid));
        }
        Ok(list.providers)
    }

    /// Add a 3rd-party provider from the form as typed (validated locally), or change the one with `id`.
    pub async fn save_provider(
        &self,
        target_id: &str,
        form: Value,
        id: Option<&str>,
    ) -> Result<ProviderView> {
        let path = provider_path(target_id, id)?;
        let input = parse_provider_form(form, id.is_some())?;
        let method = if id.is_some() {
            Method::PUT
        } else {
            Method::POST
        };
        let call = Call::new(method, path).json(serde_json::to_value(&input)?);
        let saved: ProviderView = parse(
            self.0.send_profile(call).await?,
            "Invalid provider response.",
        )?;
        match saved.valid() {
            true => Ok(saved),
            false => Err(ServiceError::new("Invalid provider response.")),
        }
    }

    pub async fn remove_provider(&self, target_id: &str, id: &str) -> Result<()> {
        let call = Call::new(Method::DELETE, provider_path(target_id, Some(id))?);
        self.0.send_profile(call).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn proxy_ids_are_checked() {
        assert_eq!(
            proxy_path("m", Some(&"b".repeat(32))).unwrap(),
            format!("/targets/m/proxies/{}", "b".repeat(32))
        );
        assert_eq!(
            proxy_path("m", Some("B")).unwrap_err().message,
            "Choose a proxy."
        );
    }
    #[test]
    fn proxies_are_checked() {
        let view = json!({
            "id": "b".repeat(32), "name": "Office", "type": "http", "host": "proxy.example.com", "port": 8443,
            "username": null, "tls": true, "skipTlsVerify": false, "noProxy": ["localhost"], "hasPassword": true,
        });
        assert!(
            serde_json::from_value::<ProxyView>(view.clone())
                .unwrap()
                .valid()
        );
        let mut no_username = view.clone();
        no_username.as_object_mut().unwrap().remove("username");
        assert!(serde_json::from_value::<ProxyView>(no_username).is_err());
        let mut ftp = view;
        ftp["type"] = json!("ftp");
        assert!(!serde_json::from_value::<ProxyView>(ftp).unwrap().valid());
    }
}

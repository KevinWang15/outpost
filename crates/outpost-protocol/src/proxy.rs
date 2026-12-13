//! Per-machine HTTP CONNECT / SOCKS5 proxies, validation, CIDR `no_proxy` matching, and env builder.

use crate::error::ValidationError;
use crate::validate::{is_hex_lower, is_plain_text, is_valid_name, Patch};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::net::Ipv4Addr;

pub const MAX_PROXIES: usize = 32;
pub const MAX_NO_PROXY_ENTRIES: usize = 64;
pub const DEFAULT_NO_PROXY: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
// HTTPS makes reqwest open a CONNECT tunnel through the session listener.
pub const PROXY_TEST_URL: &str = "https://captive.apple.com/hotspot-detect.html";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ProxyType {
    Http,
    Socks5,
}

impl ProxyType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Http => "HTTP (CONNECT)",
            Self::Socks5 => "SOCKS5",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Http => 3128,
            Self::Socks5 => 1080,
        }
    }
}

pub fn is_proxy_id(id: &str) -> bool {
    is_hex_lower(id, 32)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyChoice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proxy {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ProxyType,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub tls: bool,
    pub skip_tls_verify: bool,
    pub no_proxy: Vec<String>,
}

impl Proxy {
    pub fn to_view(&self) -> ProxyView {
        ProxyView {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind,
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            has_password: self.password.is_some(),
            tls: self.tls,
            skip_tls_verify: self.skip_tls_verify,
            no_proxy: self.no_proxy.clone(),
        }
    }

    pub fn to_choice(&self) -> ProxyChoice {
        ProxyChoice { id: self.id.clone(), name: self.name.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyView {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ProxyType,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub has_password: bool,
    pub tls: bool,
    pub skip_tls_verify: bool,
    pub no_proxy: Vec<String>,
}

impl ProxyView {
    pub fn summary(&self) -> String {
        let scheme = match (self.kind, self.tls) {
            (ProxyType::Socks5, _) => "socks5",
            (ProxyType::Http, true) => "https",
            (ProxyType::Http, false) => "http",
        };
        let mut parts = vec![format!("{scheme}://{}:{}", self.host, self.port)];
        if let Some(ref user) = self.username {
            parts.push(format!("signs in as {user}"));
        }
        if self.skip_tls_verify {
            parts.push("certificate not checked".to_string());
        }
        parts.join(" · ")
    }
}

/// Request payload for saving a proxy (`password` omitted keeps stored password; `null` clears it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyInput {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ProxyType,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub password: Patch<Option<String>>,
    pub tls: bool,
    pub skip_tls_verify: bool,
    pub no_proxy: Vec<String>,
}

impl ProxyInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_valid_name(&self.name) {
            return Err(ValidationError::new("Enter a name of up to 80 characters."));
        }
        if !is_valid_proxy_host(&self.host) {
            return Err(ValidationError::new(
                "Enter the proxy host name or IP address, without a scheme or port.",
            ));
        }
        if self.port == 0 {
            return Err(ValidationError::new("Enter a port from 1 to 65535."));
        }
        if let Some(ref user) = self.username
            && !is_plain_text(user, 255)
        {
            return Err(ValidationError::new(
                "Usernames and passwords are up to 255 characters, without control characters.",
            ));
        }
        if let Patch::Set(Some(ref pw)) = self.password {
            if !is_plain_text(pw, 255) {
                return Err(ValidationError::new(
                    "Usernames and passwords are up to 255 characters, without control characters.",
                ));
            }
            if self.username.is_none() {
                return Err(ValidationError::new("Enter the username for the password."));
            }
        }
        if self.no_proxy.len() > MAX_NO_PROXY_ENTRIES
            || self.no_proxy.iter().any(|e| !is_valid_no_proxy_entry(e))
        {
            return Err(ValidationError::new(
                "No proxy entries are host names, domains like .example.com, IP addresses or CIDR ranges, up to 64.",
            ));
        }
        if self.kind == ProxyType::Socks5 && (self.tls || self.skip_tls_verify) {
            return Err(ValidationError::new("TLS settings apply to HTTP proxies only."));
        }
        if self.skip_tls_verify && !self.tls {
            return Err(ValidationError::new(
                "Skip TLS verification applies to a proxy reached over TLS.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyTestResult {
    pub url: String,
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub milliseconds: u64,
    pub direct: bool,
}

fn is_valid_proxy_host(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'[' | b']' | b'-')
        })
}

fn is_valid_no_proxy_entry(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'*' | b'_' | b':' | b'[' | b']' | b'/' | b'-')
        })
}

/// Whether `host` bypasses the proxy: exact name/IP, domain suffix (`example.com`, `.example.com`,
/// `*.example.com`), `*`, or IPv4 CIDR range.
pub fn bypasses_proxy(host: &str, no_proxy: &[String]) -> bool {
    let name = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    no_proxy.iter().any(|raw| {
        let entry = raw.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        if entry == "*" {
            return true;
        }
        if let Some((base, bits)) = entry.split_once('/') {
            return in_ipv4_cidr(&name, base, bits);
        }
        let domain = entry.strip_prefix("*.").or_else(|| entry.strip_prefix('.')).unwrap_or(&entry);
        name == domain || name.ends_with(&format!(".{domain}"))
    })
}

fn in_ipv4_cidr(address: &str, base: &str, bits: &str) -> bool {
    let (Ok(ip), Ok(net), Ok(prefix)) =
        (address.parse::<Ipv4Addr>(), base.parse::<Ipv4Addr>(), bits.parse::<u32>())
    else {
        return false;
    };
    if prefix > 32 {
        return false;
    }
    let mask = if prefix == 0 { 0u32 } else { u32::MAX << (32 - prefix) };
    (u32::from(ip) & mask) == (u32::from(net) & mask)
}

/// Environment variables injected into a coding tool to route traffic through the session's loopback proxy.
pub fn proxy_environment(port: u16, password: &str, no_proxy: &[String]) -> BTreeMap<String, String> {
    let url = format!("http://outpost:{password}@127.0.0.1:{port}");
    let mut seen = HashSet::new();
    let mut bypass = Vec::new();
    for item in DEFAULT_NO_PROXY.iter().copied().chain(no_proxy.iter().map(String::as_str)) {
        if seen.insert(item) {
            bypass.push(item);
        }
    }
    let bypass_str = bypass.join(",");
    BTreeMap::from([
        ("HTTPS_PROXY".to_string(), url.clone()),
        ("HTTP_PROXY".to_string(), url.clone()),
        ("ALL_PROXY".to_string(), url.clone()),
        ("https_proxy".to_string(), url.clone()),
        ("http_proxy".to_string(), url.clone()),
        ("all_proxy".to_string(), url),
        ("NO_PROXY".to_string(), bypass_str.clone()),
        ("no_proxy".to_string(), bypass_str),
        ("NODE_USE_ENV_PROXY".to_string(), "1".to_string()),
    ])
}

//! Shared primitive validators, shell quoting, URL/origin hygiene, and `Patch<T>` JSON semantics.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::net::IpAddr;
use url::Url;

/// Three-state JSON patch field distinguishing omitted (`Unchanged`), explicit `null` (`Set(None)`),
/// and explicit value (`Set(Some(v))`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Patch<T> {
    #[default]
    Unchanged,
    Set(T),
}

impl<T> Patch<T> {
    pub fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    pub fn is_set(&self) -> bool {
        matches!(self, Self::Set(_))
    }

    pub fn as_option(&self) -> Option<&T> {
        match self {
            Self::Unchanged => None,
            Self::Set(v) => Some(v),
        }
    }
}

impl<T: Serialize> Serialize for Patch<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unchanged => serializer.serialize_none(),
            Self::Set(v) => v.serialize(serializer),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Patch<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::Set)
    }
}

#[cfg(feature = "ts-export")]
impl<T: ts_rs::TS> ts_rs::TS for Patch<T> {
    type WithoutGenerics = Patch<ts_rs::Dummy>;
    type OptionInnerType = T;
    const IS_OPTION: bool = true;

    fn name(cfg: &ts_rs::Config) -> String {
        T::name(cfg)
    }

    fn inline(cfg: &ts_rs::Config) -> String {
        T::inline(cfg)
    }

    fn visit_dependencies(v: &mut impl ts_rs::TypeVisitor)
    where
        Self: 'static,
    {
        <T as ts_rs::TS>::visit_dependencies(v);
    }

    fn visit_generics(v: &mut impl ts_rs::TypeVisitor)
    where
        Self: 'static,
    {
        <T as ts_rs::TS>::visit_generics(v);
        v.visit::<T>();
    }
}

pub fn has_control_chars(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

pub fn is_plain_text(s: &str, max_chars: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max_chars && !has_control_chars(s)
}

pub fn is_valid_name(s: &str) -> bool {
    is_plain_text(s, 80) && s.chars().any(|c| !c.is_whitespace())
}

pub fn is_uuid_lower(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return false;
            }
        } else if !matches!(c, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

pub fn is_uuid_ci(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return false;
            }
        } else if !c.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

pub fn is_hex_lower(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_key_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn is_base64url_43(s: &str) -> bool {
    s.len() == 43 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn is_target_id(s: &str) -> bool {
    is_plain_text(s, 80)
}

pub fn is_windows_drive_root(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

pub fn is_absolute_machine_path(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 4096
        && !has_control_chars(s)
        && (s.starts_with('/') || is_windows_drive_root(s))
}

pub fn is_valid_root_dir(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 4096
        && !has_control_chars(s)
        && (s.starts_with("~/")
            || s.starts_with("~\\")
            || s.starts_with('/')
            || is_windows_drive_root(s))
}

pub fn is_valid_directory_query(s: &str) -> bool {
    s.is_empty() || s == "~" || is_valid_root_dir(s)
}

pub fn is_valid_ssh_host(s: &str) -> bool {
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    let b = s.as_bytes();
    if b.starts_with(b"::") {
        b[2..].iter().all(|c| c.is_ascii_hexdigit() || *c == b':')
    } else {
        b[0].is_ascii_alphanumeric()
            && b[1..]
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
    }
}

pub fn is_valid_linux_user(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

pub fn is_valid_wsl_distro(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b' ' | b'-'))
}

pub fn is_valid_identity_file(s: &str) -> bool {
    (s.starts_with("~/") || s.starts_with('/')) && is_plain_text(s, 1024)
}

pub fn is_valid_env_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

pub fn is_valid_header_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                        | b'-'
                )
        })
}

pub fn is_valid_header_value(s: &str) -> bool {
    s.chars().count() <= 4096 && !s.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
}

pub fn is_valid_http_url(raw: &str, max_len: usize) -> bool {
    if raw.len() > max_len || raw.bytes().any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return false;
    }
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some_and(|h| !h.is_empty())
}

pub fn is_loopback_host(host: &str) -> bool {
    let stripped = host.trim_start_matches('[').trim_end_matches(']');
    if stripped.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match stripped.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Normalize and validate an Outpost server origin (HTTPS, or loopback HTTP, no path/creds/query).
pub fn server_origin(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|_| "Enter a valid Outpost server URL.")?;
    let host = parsed.host_str().ok_or("Enter a valid Outpost server URL.")?;
    let allowed_scheme = parsed.scheme() == "https"
        || (parsed.scheme() == "http" && is_loopback_host(host));
    if !allowed_scheme {
        return Err("Remote Outpost servers must use https://.");
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.path() != "/" && !parsed.path().is_empty())
    {
        return Err("Enter only the server origin (scheme, host and optional port).");
    }
    Ok(parsed.origin().ascii_serialization())
}

/// Validate a URL opened in the user's browser via reverse terminal signal (`browser.open`).
pub fn valid_browser_url(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 2048 || has_control_chars(raw) {
        return false;
    }
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some_and(|h| !h.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
}

/// POSIX single-quote escaping (`'...'` with `'\''`).
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn shell_join(args: &[impl AsRef<str>]) -> String {
    args.iter().map(|a| shell_quote(a.as_ref())).collect::<Vec<_>>().join(" ")
}

/// Format a path/word for pasting into a shell prompt (quotes only when shell metacharacters appear).
pub fn shell_word(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'-'))
    {
        value.to_string()
    } else {
        shell_quote(value)
    }
}

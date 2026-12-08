//! Loopback guards, strict `Host`/`Origin` header parsing, and `OUTPOST_TRUST_PROXY` CIDR extraction.

use axum::http::HeaderMap;
use ipnet::IpNet;
use std::net::IpAddr;
use url::Url;

/// Validate `HOST` in local / non-production mode (loopback only).
pub fn loopback_host(value: Option<&str>, setting: &str) -> Result<String, String> {
    let host = value.unwrap_or("127.0.0.1");
    match host {
        "127.0.0.1" | "::1" => Ok(host.to_owned()),
        "localhost" => Ok("127.0.0.1".to_owned()),
        _ => Err(format!(
            "{setting} must be 127.0.0.1, ::1, or localhost. Outpost only supports loopback access."
        )),
    }
}

/// Normalize IPv4-mapped IPv6 addresses (`::ffff:127.0.0.1` -> `127.0.0.1`).
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

pub fn is_loopback_ip(ip: IpAddr) -> bool {
    canonical_ip(ip).is_loopback()
}

pub fn is_loopback_address(address: &str) -> bool {
    if address == "::1" {
        return true;
    }
    let stripped = address.strip_prefix("::ffff:").unwrap_or(address);
    stripped
        .parse::<IpAddr>()
        .map(is_loopback_ip)
        .unwrap_or(false)
}

pub fn is_loopback_name(hostname: &str) -> bool {
    let clean = hostname.trim_start_matches('[').trim_end_matches(']');
    clean.eq_ignore_ascii_case("localhost") || is_loopback_address(clean)
}

/// Parse an HTTP `Host` header strictly: reject credentials, paths, queries, or fragments.
pub fn parse_host_header(host: Option<&str>, protocol: &str) -> Option<Url> {
    let host = host?.trim();
    if host.is_empty() {
        return None;
    }
    let url = Url::parse(&format!("{protocol}//{host}")).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url)
}

/// Parse an HTTP `Origin` header strictly: reject credentials, paths, queries, or fragments.
pub fn parse_origin_header(origin: Option<&str>) -> Option<Url> {
    let origin = origin?.trim();
    if origin.is_empty() {
        return None;
    }
    let url = Url::parse(origin).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url)
}

/// Format `host[:port]` canonically matching WHATWG `URL.host` (omitting default port).
pub fn url_host_port(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    }
}

/// Configured reverse-proxy CIDR trust list (`OUTPOST_TRUST_PROXY`).
#[derive(Debug, Clone, Default)]
pub struct TrustProxy {
    nets: Vec<IpNet>,
    trust_loopback: bool,
}

impl TrustProxy {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::default());
        };
        let mut nets = Vec::new();
        let mut trust_loopback = false;
        for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if part.eq_ignore_ascii_case("loopback") {
                trust_loopback = true;
                continue;
            }
            if let Ok(net) = part.parse::<IpNet>() {
                nets.push(net);
            } else if let Ok(ip) = part.parse::<IpAddr>() {
                nets.push(IpNet::from(canonical_ip(ip)));
            } else {
                return Err(format!("Invalid OUTPOST_TRUST_PROXY entry: {part}"));
            }
        }
        Ok(Self { nets, trust_loopback })
    }

    pub fn is_trusted(&self, ip: IpAddr) -> bool {
        let ip = canonical_ip(ip);
        if self.trust_loopback && ip.is_loopback() {
            return true;
        }
        self.nets.iter().any(|net| net.contains(&ip))
    }

    /// Resolve effective client IP from socket peer + `X-Forwarded-For` walking right-to-left
    /// through trusted proxies only.
    pub fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let peer = canonical_ip(peer);
        if !self.is_trusted(peer) {
            return peer;
        }
        let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) else {
            return peer;
        };
        let hops: Vec<IpAddr> = xff
            .split(',')
            .filter_map(|p| p.trim().parse::<IpAddr>().ok().map(canonical_ip))
            .collect();
        if hops.is_empty() {
            return peer;
        }
        for &hop in hops.iter().rev() {
            if !self.is_trusted(hop) {
                return hop;
            }
        }
        hops[0]
    }
}

/// Parse an HTTP `Cookie` header into a map of cookie name -> value.
pub fn parse_cookies(headers: &HeaderMap) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for val in headers.get_all(axum::http::header::COOKIE) {
        let Ok(raw) = val.to_str() else { continue };
        for pair in raw.split(';') {
            if let Some((k, v)) = pair.split_once('=') {
                let name = k.trim();
                if !name.is_empty() {
                    out.insert(name.to_owned(), v.trim().to_owned());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn host_origin_and_trust_proxy_work() {
        assert!(is_loopback_address("127.0.0.1"));
        assert!(is_loopback_address("::ffff:127.0.0.1"));
        assert!(is_loopback_address("::1"));
        assert!(!is_loopback_address("10.0.0.1"));
        assert!(is_loopback_name("localhost"));
        assert!(is_loopback_name("[::1]"));

        assert!(parse_host_header(Some("127.0.0.1:6620"), "http:").is_some());
        assert!(parse_host_header(Some("user@127.0.0.1"), "http:").is_none());
        assert!(parse_host_header(Some("127.0.0.1/path"), "http:").is_none());
        assert!(parse_origin_header(Some("https://outpost.example.com")).is_some());
        assert!(parse_origin_header(Some("https://outpost.example.com/foo")).is_none());

        let tp = TrustProxy::parse(Some("loopback, 10.0.0.0/8")).unwrap();
        let mut hdrs = HeaderMap::new();
        hdrs.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.5, 10.0.0.2"));
        assert_eq!(
            tp.client_ip("127.0.0.1".parse().unwrap(), &hdrs),
            "203.0.113.5".parse::<IpAddr>().unwrap()
        );
        // Untrusted peer ignores XFF completely.
        assert_eq!(
            tp.client_ip("198.51.100.7".parse().unwrap(), &hdrs),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
    }
}

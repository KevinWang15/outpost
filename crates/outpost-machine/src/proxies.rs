//! Machine proxies CRUD in `machine.sqlite:proxies` + native `reqwest` proxy test (zero `curl`).

use crate::db::MachineDb;
use crate::error::{MachineError, MachineResult};
use crate::proxy_tunnel::ProxyListener;
use crate::state::{random_hex, StateDir};
use outpost_protocol::error::ErrorField;
use outpost_protocol::proxy::{
    bypasses_proxy, Proxy, ProxyInput, ProxyTestResult, ProxyView, MAX_PROXIES, PROXY_TEST_URL,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn list_proxies(state: &StateDir) -> MachineResult<Vec<ProxyView>> {
    let db = MachineDb::open(state)?;
    Ok(db.list_proxies()?.iter().map(Proxy::to_view).collect())
}

pub fn get_proxy(state: &StateDir, id: &str) -> MachineResult<Proxy> {
    let db = MachineDb::open(state)?;
    db.get_proxy(id)?.ok_or_else(|| MachineError::not_found("Proxy not found."))
}

pub fn session_proxy(state: &StateDir, id: &str) -> MachineResult<Proxy> {
    let db = MachineDb::open(state)?;
    db.get_proxy(id)?.ok_or_else(|| {
        MachineError::conflict(
            "This session's proxy was removed from the machine. Edit the session to choose another proxy, or No proxy.",
        )
        .with_field(ErrorField::Proxy)
    })
}

pub async fn open_session_proxy(state: &StateDir, id: &str) -> MachineResult<ProxyListener> {
    session_proxy(state, id)?;
    let st = state.clone();
    let proxy_id = id.to_owned();
    ProxyListener::start(Arc::new(move || session_proxy(&st, &proxy_id))).await
}

pub async fn save_proxy(
    state: &StateDir,
    input: ProxyInput,
    id: Option<&str>,
) -> MachineResult<ProxyView> {
    input.validate()?;
    let _lock = state.lock("proxies", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let proxies = db.list_proxies()?;
    let existing = match id {
        Some(target_id) => Some(
            proxies
                .iter()
                .find(|p| p.id == target_id)
                .ok_or_else(|| MachineError::not_found("Proxy not found."))?
                .clone(),
        ),
        None => None,
    };
    let name_trimmed = input.name.trim();
    if proxies.iter().any(|p| {
        existing.as_ref().is_none_or(|e| e.id != p.id)
            && p.name.eq_ignore_ascii_case(name_trimmed)
    }) {
        return Err(MachineError::conflict(
            "A proxy with this name already exists on this machine. Choose another name.",
        ));
    }
    if existing.is_none() && proxies.len() >= MAX_PROXIES {
        return Err(MachineError::conflict(format!(
            "A machine holds at most {MAX_PROXIES} proxies."
        )));
    }
    let password = if input.username.is_none() {
        None
    } else {
        match input.password {
            outpost_protocol::validate::Patch::Set(p) => p,
            outpost_protocol::validate::Patch::Unchanged => {
                existing.as_ref().and_then(|e| e.password.clone())
            }
        }
    };
    let proxy = Proxy {
        id: existing.map(|p| p.id).unwrap_or_else(|| random_hex(16)),
        name: name_trimmed.to_owned(),
        kind: input.kind,
        host: input.host.trim().to_owned(),
        port: input.port,
        tls: input.tls,
        username: input.username,
        password,
        skip_tls_verify: input.skip_tls_verify,
        no_proxy: input.no_proxy,
    };
    db.upsert_proxy(&proxy)?;
    Ok(proxy.to_view())
}

pub async fn remove_proxy(state: &StateDir, id: &str) -> MachineResult<()> {
    let _lock = state.lock("proxies", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let proxy = db
        .get_proxy(id)?
        .ok_or_else(|| MachineError::not_found("Proxy not found."))?;
    let users: Vec<String> = db
        .list_sessions()?
        .into_iter()
        .filter(|s| s.config.launch.proxy.as_deref() == Some(proxy.id.as_str()))
        .map(|s| s.name)
        .collect();
    if !users.is_empty() {
        return Err(MachineError::conflict(format!(
            "{} is used by {}. Choose another proxy for them first.",
            proxy.name,
            users.join(", ")
        )));
    }
    db.delete_proxy(&proxy.id)?;
    Ok(())
}

/// Test a proxy end-to-end by opening its session CONNECT listener and fetching `url` with
/// native Rust `reqwest` (using CONNECT tunneling just like coding tools do — zero `curl`!).
pub async fn test_proxy(
    state: &StateDir,
    id: &str,
    url_override: Option<&str>,
) -> MachineResult<ProxyTestResult> {
    let proxy = get_proxy(state, id)?;
    let test_url = url_override.unwrap_or(PROXY_TEST_URL);
    let parsed = url::Url::parse(test_url)
        .map_err(|_| MachineError::bad_request("Invalid proxy test URL."))?;
    let host = parsed.host_str().unwrap_or("");
    let direct = bypasses_proxy(host, &proxy.no_proxy);

    let listener = open_session_proxy(state, &proxy.id).await?;
    let started = Instant::now();
    let result = async {
        // Tunnel through our loopback CONNECT listener unless bypassed.
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .no_proxy();
        if !direct {
            let proxy_url = format!("http://outpost:{}@127.0.0.1:{}", listener.password, listener.port);
            let req_proxy = reqwest::Proxy::all(&proxy_url)
                .map_err(|e| MachineError::internal(e.to_string()))?;
            builder = builder.proxy(req_proxy);
        }
        let client = builder.build().map_err(|e| MachineError::internal(e.to_string()))?;
        let resp = client.get(test_url).send().await.map_err(|e| {
            MachineError::bad_gateway(
                listener.last_failure().unwrap_or_else(|| e.to_string()),
            )
        })?;
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        if status != 200 || !body.to_ascii_lowercase().contains("<title>success</title>") {
            return Err(MachineError::bad_gateway(format!(
                "{test_url} answered HTTP {status} without its Success page. The proxy may block it or want a sign-in page first."
            )));
        }
        Ok(ProxyTestResult {
            url: test_url.to_owned(),
            milliseconds: started.elapsed().as_millis() as u64,
            direct,
        })
    }
    .await;

    listener.close();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use outpost_protocol::proxy::ProxyType;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn default_proxy_test_opens_a_connect_tunnel() {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path().join(".outpost"));
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let proxy = Proxy {
            id: "a".repeat(32),
            name: "Test".into(),
            kind: ProxyType::Http,
            host: "127.0.0.1".into(),
            port: upstream.local_addr().unwrap().port(),
            username: None,
            password: None,
            tls: false,
            skip_tls_verify: false,
            no_proxy: vec![],
        };
        MachineDb::open(&state).unwrap().upsert_proxy(&proxy).unwrap();

        // Stop at the upstream handshake so the test never needs to contact Apple.
        let handshake = async {
            let (stream, _) = upstream.accept().await.unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).await.unwrap();
            line
        };
        tokio::select! {
            line = handshake => assert_eq!(line, "CONNECT captive.apple.com:443 HTTP/1.1\r\n"),
            result = test_proxy(&state, &proxy.id, None) => {
                panic!("Proxy test finished before opening a tunnel: {result:?}");
            }
        }
    }
}

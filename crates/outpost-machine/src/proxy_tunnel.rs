//! Per-session loopback HTTP CONNECT listener (`127.0.0.1:0`) tunneling through HTTP,
//! HTTPS (TLS-CONNECT), or SOCKS5 upstream proxies with `no_proxy` CIDR/wildcard bypass.

use crate::error::MachineResult;
use crate::providers::CaptureCertVerifier;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use outpost_protocol::proxy::{bypasses_proxy, proxy_environment, Proxy, ProxyType};
use rustls::pki_types::ServerName;
use rustls::RootCertStore;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

const MAX_CONCURRENT_TUNNELS: usize = 512;
const MAX_HEADER_BYTES: usize = 16 * 1024;

pub struct ProxyListener {
    pub port: u16,
    pub password: String,
    proxy_for: Arc<dyn Fn() -> MachineResult<Proxy> + Send + Sync>,
    shutdown_tx: watch::Sender<bool>,
    last_failure: Arc<Mutex<Option<String>>>,
}

impl ProxyListener {
    pub async fn start(
        proxy_for: Arc<dyn Fn() -> MachineResult<Proxy> + Send + Sync>,
    ) -> MachineResult<Self> {
        let mut pw_raw = [0u8; 9];
        getrandom::fill(&mut pw_raw).expect("OS CSPRNG");
        let password = URL_SAFE_NO_PAD.encode(pw_raw);
        let expected_auth = format!(
            "Basic {}",
            STANDARD.encode(format!("outpost:{password}"))
        )
        .into_bytes();

        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let last_failure = Arc::new(Mutex::new(None::<String>));
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TUNNELS));

        let pf = proxy_for.clone();
        let lf = last_failure.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((client, _)) = accepted else {
                            continue;
                        };
                        let _ = client.set_nodelay(true);
                        let Ok(permit) = sem.clone().try_acquire_owned() else {
                            drop(client);
                            continue;
                        };
                        let pf = pf.clone();
                        let lf = lf.clone();
                        let auth = expected_auth.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            handle_client(client, &auth, pf, lf).await;
                        });
                    }
                }
            }
        });

        Ok(Self { port, password, proxy_for, shutdown_tx, last_failure })
    }

    pub fn environment(&self) -> MachineResult<BTreeMap<String, String>> {
        let proxy = (self.proxy_for)()?;
        Ok(proxy_environment(self.port, &self.password, &proxy.no_proxy))
    }

    pub fn last_failure(&self) -> Option<String> {
        self.last_failure.lock().ok().and_then(|g| g.clone())
    }

    pub fn close(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

impl Drop for ProxyListener {
    fn drop(&mut self) {
        self.close();
    }
}

enum UpstreamStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for UpstreamStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for UpstreamStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

fn parse_target(authority: &str) -> Option<(String, u16)> {
    let (host, port_s) = if let Some(rest) = authority.strip_prefix('[') {
        let (h, tail) = rest.split_once("]:")?;
        if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.') {
            return None;
        }
        (h, tail)
    } else {
        let (h, p) = authority.split_once(':')?;
        if h.is_empty()
            || !h
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return None;
        }
        (h, p)
    };
    let port: u16 = port_s.parse().ok()?;
    (port >= 1).then(|| (host.to_owned(), port))
}

async fn read_until_header_end<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = buf[..pos + 4].to_vec();
            let extra = buf[pos + 4..].to_vec();
            return Ok((head, extra));
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err("the handshake is too long".into());
        }
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("the connection closed during the handshake".into());
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

async fn send_http_reply(
    client: &mut TcpStream,
    code: u16,
    reason: &str,
    body: &str,
    extra_header: &str,
) {
    let text = format!("{body}\n");
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n{extra_header}Connection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = client.write_all(resp.as_bytes()).await;
    let _ = client.shutdown().await;
}

fn build_tls_connector(skip_verify: bool) -> Result<TlsConnector, String> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = if skip_verify {
        let (verifier, _) = CaptureCertVerifier::new();
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth()
    } else {
        let mut roots = RootCertStore::empty();
        for cert in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(cert);
        }
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth()
    };
    Ok(TlsConnector::from(Arc::new(cfg)))
}

fn socks_error_text(code: u8) -> &'static str {
    match code {
        1 => "general failure",
        2 => "connection not allowed by its rules",
        3 => "network unreachable",
        4 => "host unreachable",
        5 => "connection refused",
        6 => "time to live expired",
        7 => "command not supported",
        8 => "address type not supported",
        _ => "unexpected SOCKS5 error",
    }
}

async fn open_upstream_tunnel(
    proxy: &Proxy,
    target_authority: &str,
    dest_host: &str,
    dest_port: u16,
) -> Result<(UpstreamStream, Vec<u8>), String> {
    let tcp = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|e| e.to_string())?;
    let _ = tcp.set_nodelay(true);

    let mut upstream = if proxy.kind == ProxyType::Http && proxy.tls {
        let connector = build_tls_connector(proxy.skip_tls_verify)?;
        let server_name = ServerName::try_from(proxy.host.clone()).map_err(|e| e.to_string())?;
        let tls = connector.connect(server_name, tcp).await.map_err(|e| e.to_string())?;
        UpstreamStream::Tls(Box::new(tls))
    } else {
        UpstreamStream::Plain(tcp)
    };

    match proxy.kind {
        ProxyType::Http => {
            let mut req = format!(
                "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\n"
            );
            if let Some(ref user) = proxy.username {
                let pass = proxy.password.as_deref().unwrap_or("");
                let token = STANDARD.encode(format!("{user}:{pass}"));
                req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
            }
            req.push_str("\r\n");
            upstream.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
            let (head, early) = read_until_header_end(&mut upstream).await?;
            let first_line = String::from_utf8_lossy(&head)
                .lines()
                .next()
                .unwrap_or("")
                .to_owned();
            let ok = first_line.starts_with("HTTP/1.1 200")
                || first_line.starts_with("HTTP/1.0 200");
            if !ok {
                return Err(format!(
                    "the proxy answered {}",
                    if first_line.is_empty() { "something other than HTTP" } else { &first_line }
                ));
            }
            Ok((upstream, early))
        }
        ProxyType::Socks5 => {
            let methods: &[u8] = if proxy.username.is_some() { &[5, 2, 0x00, 0x02] } else { &[5, 1, 0x00] };
            upstream.write_all(methods).await.map_err(|e| e.to_string())?;
            let mut greeting = [0u8; 2];
            upstream.read_exact(&mut greeting).await.map_err(|e| e.to_string())?;
            if greeting[0] != 5 {
                return Err("it is not a SOCKS5 proxy".into());
            }
            if greeting[1] == 0xff {
                return Err("it accepts none of the offered sign-in methods".into());
            }
            if greeting[1] == 0x02 {
                let user = proxy.username.as_deref().unwrap_or("").as_bytes();
                let pass = proxy.password.as_deref().unwrap_or("").as_bytes();
                if user.len() > 255 || pass.len() > 255 {
                    return Err("proxy credentials exceed SOCKS5 limit".into());
                }
                let mut auth_msg = Vec::with_capacity(3 + user.len() + pass.len());
                auth_msg.push(1);
                auth_msg.push(user.len() as u8);
                auth_msg.extend_from_slice(user);
                auth_msg.push(pass.len() as u8);
                auth_msg.extend_from_slice(pass);
                upstream.write_all(&auth_msg).await.map_err(|e| e.to_string())?;
                let mut auth_resp = [0u8; 2];
                upstream.read_exact(&mut auth_resp).await.map_err(|e| e.to_string())?;
                if auth_resp[1] != 0 {
                    return Err("it refused the username or password".into());
                }
            }

            let mut req = vec![5, 1, 0];
            if let Ok(ip) = dest_host.parse::<IpAddr>() {
                match ip {
                    IpAddr::V4(v4) => {
                        req.push(1);
                        req.extend_from_slice(&v4.octets());
                    }
                    IpAddr::V6(v6) => {
                        req.push(4);
                        req.extend_from_slice(&v6.octets());
                    }
                }
            } else {
                let hb = dest_host.as_bytes();
                if hb.len() > 255 {
                    return Err("target host is too long for SOCKS5".into());
                }
                req.push(3);
                req.push(hb.len() as u8);
                req.extend_from_slice(hb);
            }
            req.extend_from_slice(&dest_port.to_be_bytes());
            upstream.write_all(&req).await.map_err(|e| e.to_string())?;

            let mut hdr = [0u8; 4];
            upstream.read_exact(&mut hdr).await.map_err(|e| e.to_string())?;
            if hdr[1] != 0 {
                return Err(format!("it could not connect: {}", socks_error_text(hdr[1])));
            }
            let addr_len = match hdr[3] {
                1 => 4usize,
                4 => 16usize,
                3 => {
                    let mut len_b = [0u8; 1];
                    upstream.read_exact(&mut len_b).await.map_err(|e| e.to_string())?;
                    usize::from(len_b[0])
                }
                _ => return Err("unexpected SOCKS5 address type".into()),
            };
            let mut skip = vec![0u8; addr_len + 2];
            upstream.read_exact(&mut skip).await.map_err(|e| e.to_string())?;
            Ok((upstream, Vec::new()))
        }
    }
}

async fn handle_client(
    mut client: TcpStream,
    expected_auth: &[u8],
    proxy_for: Arc<dyn Fn() -> MachineResult<Proxy> + Send + Sync>,
    last_failure: Arc<Mutex<Option<String>>>,
) {
    let Ok(Ok((head, sent_after))) =
        tokio::time::timeout(Duration::from_secs(30), read_until_header_end(&mut client)).await
    else {
        return;
    };

    let head_str = String::from_utf8_lossy(&head);
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    let given_auth = lines
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            name.eq_ignore_ascii_case("proxy-authorization").then(|| val.trim().as_bytes())
        })
        .unwrap_or(b"");

    let auth_ok = given_auth.len() == expected_auth.len()
        && bool::from(given_auth.ct_eq(expected_auth));
    if !auth_ok {
        send_http_reply(
            &mut client,
            407,
            "Proxy Authentication Required",
            "Use the session's own proxy address.",
            "Proxy-Authenticate: Basic realm=\"Outpost\"\r\n",
        )
        .await;
        return;
    }

    if method != "CONNECT" {
        send_http_reply(
            &mut client,
            405,
            "Method Not Allowed",
            "Outpost's session proxy only opens CONNECT tunnels. Add this host to the proxy's No proxy list to reach it directly.",
            "Allow: CONNECT\r\n",
        )
        .await;
        return;
    }

    let Some((dest_host, dest_port)) = parse_target(target) else {
        send_http_reply(
            &mut client,
            400,
            "Bad Request",
            &format!("{target} is not a host and port."),
            "",
        )
        .await;
        return;
    };

    let fail = |msg: String, last_failure: &Arc<Mutex<Option<String>>>| {
        if let Ok(mut g) = last_failure.lock() {
            *g = Some(msg.clone());
        }
        msg
    };

    let proxy = match proxy_for() {
        Ok(p) => p,
        Err(err) => {
            let msg = fail(err.message, &last_failure);
            send_http_reply(&mut client, 502, "Bad Gateway", &msg, "").await;
            return;
        }
    };

    let tunnel = if bypasses_proxy(&dest_host, &proxy.no_proxy) {
        tokio::time::timeout(
            Duration::from_secs(20),
            TcpStream::connect((dest_host.as_str(), dest_port)),
        )
        .await
        .map_err(|_| "it did not answer in time".to_owned())
        .and_then(|r| r.map_err(|e| e.to_string()))
        .map(|s| {
            let _ = s.set_nodelay(true);
            (UpstreamStream::Plain(s), Vec::new())
        })
    } else {
        tokio::time::timeout(
            Duration::from_secs(20),
            open_upstream_tunnel(&proxy, target, &dest_host, dest_port),
        )
        .await
        .map_err(|_| "it did not answer in time".to_owned())
        .and_then(|r| r)
    };

    let (mut upstream, early) = match tunnel {
        Ok(pair) => pair,
        Err(reason) => {
            let msg = fail(
                format!("Could not reach {target} through {}: {reason}.", proxy.name),
                &last_failure,
            );
            send_http_reply(&mut client, 502, "Bad Gateway", &msg, "").await;
            return;
        }
    };

    if client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.is_err() {
        return;
    }
    if !early.is_empty() && client.write_all(&early).await.is_err() {
        return;
    }
    if !sent_after.is_empty() && upstream.write_all(&sent_after).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn loopback_proxy_enforces_auth_connect_and_tunnels_http_and_socks5() {
        // 1. Start a local echo server as destination.
        let dest = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let dest_port = dest.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = dest.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = s.read(&mut buf).await {
                        let _ = s.write_all(&buf[..n]).await;
                    }
                });
            }
        });

        // 2. Start a minimal upstream HTTP CONNECT proxy.
        let upstream_proxy = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream_port = upstream_proxy.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = upstream_proxy.accept().await {
                tokio::spawn(async move {
                    let (head, _) = read_until_header_end(&mut c).await.unwrap();
                    let line = String::from_utf8_lossy(&head);
                    let target = line.split_whitespace().nth(1).unwrap();
                    let mut d = TcpStream::connect(target).await.unwrap();
                    c.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut c, &mut d).await;
                });
            }
        });

        let proxy = Proxy {
            id: "a".repeat(32),
            name: "Test".into(),
            kind: ProxyType::Http,
            host: "127.0.0.1".into(),
            port: upstream_port,
            tls: false,
            username: None,
            password: None,
            skip_tls_verify: false,
            no_proxy: vec![],
        };
        let p_clone = proxy.clone();
        let listener = ProxyListener::start(Arc::new(move || Ok(p_clone.clone()))).await.unwrap();

        // Wrong auth -> 407
        let mut bad = TcpStream::connect(("127.0.0.1", listener.port)).await.unwrap();
        bad.write_all(format!("CONNECT 127.0.0.1:{dest_port} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let (resp, _) = read_until_header_end(&mut bad).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 407"));

        // Valid auth -> 200 and full duplex tunnel works
        let mut good = TcpStream::connect(("127.0.0.1", listener.port)).await.unwrap();
        let auth = STANDARD.encode(format!("outpost:{}", listener.password));
        good.write_all(
            format!(
                "CONNECT 127.0.0.1:{dest_port} HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let (resp, _) = read_until_header_end(&mut good).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 200"));
        good.write_all(b"ping-rust").await.unwrap();
        let mut echo = [0u8; 9];
        good.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"ping-rust");
        listener.close();
    }
}

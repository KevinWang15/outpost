//! WSS establishes the outbound connection. Inside that connection HTTP/2
//! roles reverse. The Gateway initiates independently flow-controlled streams.
use super::{
    policy::{Link, Policy, SERVER_HEADER, Status, VERSION_HEADER, single, version},
    tls,
};
use crate::db::{random_token_b64url, sha256_b64url};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header::SEC_WEBSOCKET_PROTOCOL},
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, future};
use hyper::{client::conn::http2 as client, server::conn::http2 as server};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use outpost_protocol::{
    WORKSPACE_VERSION,
    validate::{is_base64url_43, is_uuid_lower},
};
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config, client_async_with_config,
    tungstenite::{
        Message, client::IntoClientRequest, handshake::server as upgrade, protocol::WebSocketConfig,
    },
};
use tokio_util::{
    io::{CopyToBytes, SinkWriter, StreamReader},
    sync::CancellationToken,
};
use tower::Service;
use url::Url;

const PATH: &str = "/v1/tunnel";
const PROTOCOL: &str = "outpost.gateway.v1";
const PAIR: &str = "/v1/pair";
const HANDSHAKE: Duration = Duration::from_secs(10);
const HEARTBEAT: Duration = Duration::from_secs(20);
const FRAME_LIMIT: usize = 256 * 1024;
pub(super) const READY: &str = "/ready";

fn buffers() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(16 * 1024)
        .max_write_buffer_size(2 * FRAME_LIMIT)
        .max_frame_size(Some(FRAME_LIMIT))
        .max_message_size(Some(FRAME_LIMIT))
}

// No pump tasks or unbounded queues. Backpressure propagates through both
// codecs. Tungstenite answers pings and handles close frames itself.
fn binary<S: AsyncRead + AsyncWrite + Send + Unpin + 'static>(
    socket: WebSocketStream<S>,
) -> impl AsyncRead + AsyncWrite + Send + Unpin {
    let stream = socket
        .filter_map(|item| {
            future::ready(match item {
                Ok(Message::Binary(b)) => Some(Ok(b)),
                Ok(Message::Ping(_) | Message::Pong(_)) => None,
                Ok(_) => Some(Err(io::ErrorKind::InvalidData.into())),
                Err(e) => Some(Err(io::Error::other(e))),
            })
        })
        .with(|b: Bytes| {
            future::ready(Ok::<_, tokio_tungstenite::tungstenite::Error>(Message::Binary(b)))
        })
        .sink_map_err(io::Error::other);
    SinkWriter::new(StreamReader::new(CopyToBytes::new(stream)))
}

pub(super) struct Listener {
    pub tcp: TcpListener,
    pub tls: TlsAcceptor,
    pub expires: Duration,
    pub policy: Arc<Policy>,
}

impl Listener {
    pub async fn run(self, shutdown: CancellationToken) -> Result<()> {
        let pending = Arc::new(Semaphore::new(32));
        let mut peers = JoinSet::new();
        let listener = Arc::new(self);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                Some(done) = peers.join_next() => {
                    if let Err(error) = done {
                        tracing::error!(%error, "Gateway tunnel task failed");
                    }
                }
                accepted = listener.tcp.accept() => {
                    let (tcp, _) = match accepted {
                        Ok(peer) => peer,
                        Err(error) => {
                            tracing::warn!(%error, "Gateway listener could not accept a connection");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                    };
                    let Ok(permit) = pending.clone().try_acquire_owned() else { continue };
                    let this = listener.clone();
                    let stop = shutdown.child_token();
                    peers.spawn(async move {
                        this.serve_peer(tcp, permit, stop).await;
                    });
                }
            }
        }
        peers.shutdown().await;
        Ok(())
    }

    async fn serve_peer(
        &self,
        tcp: TcpStream,
        permit: tokio::sync::OwnedSemaphorePermit,
        stop: CancellationToken,
    ) {
        let (ws, release, io, expiry) = match timeout(HANDSHAKE, self.upgrade(tcp)).await {
            Ok(Ok(Some(tunnel))) => tunnel,
            Ok(Ok(None)) => return,
            _ => {
                tracing::debug!("Gateway refused tunnel handshake");
                return;
            }
        };
        let mut builder = client::Builder::new(TokioExecutor::new());
        builder
            .timer(TokioTimer::new())
            .keep_alive_interval(HEARTBEAT)
            .keep_alive_timeout(HANDSHAKE)
            .keep_alive_while_idle(true)
            .max_header_list_size(16 * 1024)
            .max_send_buf_size(64 * 1024);
        let Ok((mut sender, connection)) = builder.handshake::<_, Body>(TokioIo::new(io)).await
        else {
            return;
        };
        tokio::pin!(connection);
        let probe =
            Request::get(format!("https://workstation{READY}")).body(Body::empty()).unwrap();
        let terminal = tokio::select! {
            _ = &mut connection => return,
            _ = stop.cancelled() => return,
            _ = sleep_until(expiry) => return,
            result = timeout(HANDSHAKE, sender.send_request(probe)) => {
                let Ok(Ok(response)) = result else { return; };
                if response.status() != StatusCode::NO_CONTENT { return; }
                single(response.headers(), super::terminal::CAPABILITY) == Some("1")
            }
        };
        drop(permit);
        let link = Arc::new(Link { version: release, terminal, sender, closed: stop });
        if !ws.attach(link.clone()) {
            return;
        }
        tracing::info!(workstation = %ws.id, version = %link.version, "Gateway connected");
        tokio::select! {
            _ = &mut connection => {},
            _ = link.closed.cancelled() => {},
            _ = sleep_until(expiry) => {},
        }
        ws.detach(&link);
        tracing::info!(workstation = %ws.id, "Gateway disconnected");
    }

    async fn upgrade(
        &self,
        tcp: TcpStream,
    ) -> Result<
        Option<(
            Arc<super::policy::Workstation>,
            semver::Version,
            impl AsyncRead + AsyncWrite + Send + Unpin + use<>,
            Instant,
        )>,
    > {
        tcp.set_nodelay(true)?;
        let tls = self.tls.accept(tcp).await?;
        let expiry = Instant::now() + tls::lifetime(self.expires)?;
        let mut admission = None;
        #[expect(
            clippy::result_large_err,
            reason = "Required by the Tungstenite handshake callback"
        )]
        let check = |req: &upgrade::Request, mut resp: upgrade::Response| {
            let reject = |status| {
                let mut r = upgrade::ErrorResponse::new(None);
                *r.status_mut() = status;
                r
            };
            let h = req.headers();
            let denied = || reject(StatusCode::FORBIDDEN);
            if single(h, SEC_WEBSOCKET_PROTOCOL.as_str()) != Some(PROTOCOL)
                || h.contains_key("origin")
            {
                return Err(denied());
            }
            let token = single(h, "authorization")
                .and_then(|v| v.strip_prefix("Bearer "))
                .filter(|v| is_base64url_43(v))
                .ok_or_else(denied)?;
            let observed = single(h, VERSION_HEADER)
                .and_then(version)
                .ok_or_else(|| reject(StatusCode::BAD_REQUEST))?;
            match req.uri().path_and_query().map(|p| p.as_str()) {
                Some(PAIR) if !h.contains_key(SERVER_HEADER) => {
                    let digest = sha256_b64url(token.as_bytes());
                    let email = self.policy.preview(&digest).ok_or_else(denied)?;
                    if !self.policy.admits(&observed) {
                        return Err(reject(StatusCode::UPGRADE_REQUIRED));
                    }
                    admission = Some(Admission::Pair { digest, email });
                }
                Some(PATH) => {
                    let id = single(h, SERVER_HEADER).ok_or_else(denied)?;
                    let ws = self.policy.authenticate(id, token).ok_or_else(denied)?;
                    if !self.policy.admits(&observed) {
                        tracing::warn!(workstation = %ws.id, version = %observed,
                            minimum = ?self.policy.minimum, "Gateway requires a newer personal server");
                        let mut state = ws.state.lock();
                        if !matches!(state.status, Status::Connected(_)) {
                            state.status = Status::Outdated(observed);
                        }
                        return Err(reject(StatusCode::UPGRADE_REQUIRED));
                    }
                    admission = Some(Admission::Tunnel(ws, observed));
                }
                _ => return Err(denied()),
            }
            resp.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, PROTOCOL.parse().unwrap());
            Ok(resp)
        };
        let mut socket = accept_hdr_async_with_config(tls, check, Some(buffers())).await?;
        match admission.context("missing admission")? {
            Admission::Tunnel(ws, v) => Ok(Some((ws, v, binary(socket), expiry))),
            Admission::Pair { digest, email } => {
                let preview = Preview { email, notice: self.policy.notice.clone() };
                send_json(&mut socket, &preview).await?;
                // A preview closes here. Only explicit confirmation on the selected server sends a registration.
                let Some(Message::Text(text)) = socket.next().await.transpose()? else {
                    return Ok(None);
                };
                let request: Register = serde_json::from_str(&text)?;
                let answer = match self
                    .policy
                    .register(&digest, request.name, request.credential_hash)
                    .await
                {
                    Ok(id) => Registered::Connected(id),
                    Err(e) if e.status == StatusCode::CONFLICT => Registered::Duplicate,
                    Err(_) => Registered::Rejected,
                };
                send_json(&mut socket, &answer).await?;
                Ok(None)
            }
        }
    }
}

enum Admission {
    Pair { digest: String, email: String },
    Tunnel(Arc<super::policy::Workstation>, semver::Version),
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    pub email: String,
    pub notice: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Register {
    name: String,
    credential_hash: String,
}

#[derive(Serialize, Deserialize)]
enum Registered {
    Connected(String),
    Duplicate,
    Rejected,
}

async fn send_json<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    data: &impl Serialize,
) -> Result<()> {
    socket.send(Message::Text(serde_json::to_string(data)?.into())).await?;
    Ok(())
}

type Socket = WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>;

async fn receive<T: serde::de::DeserializeOwned>(socket: &mut Socket) -> Result<T> {
    let Some(Message::Text(text)) = socket.next().await.transpose()? else {
        bail!("missing Gateway response")
    };
    Ok(serde_json::from_str(&text)?)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Destination {
    pub address: String,
    pub pins: Vec<String>,
}

impl Destination {
    pub fn code(&self, secret: &str) -> String {
        format!("op1|{}|{}|{secret}", self.address, self.pins.join(","))
    }

    pub fn parse(code: &str) -> Result<(Self, &str)> {
        let mut parts = code.trim().split('|');
        ensure!(code.len() <= 512 && parts.next() == Some("op1"), "invalid token");
        let address = parts.next().context("missing Gateway")?.to_owned();
        let pins = parts.next().context("missing pin")?.split(',').map(str::to_string).collect();
        let secret = parts.next().context("missing token")?;
        ensure!(parts.next().is_none() && is_base64url_43(secret), "invalid token");
        let destination = Self { address, pins };
        destination.endpoint()?;
        Ok((destination, secret))
    }

    fn endpoint(&self) -> Result<Url> {
        ensure!(
            (1..=2).contains(&self.pins.len()) && self.pins.iter().all(|p| is_base64url_43(p)),
            "invalid pins"
        );
        let url = Url::parse(&format!("wss://{}/", self.address))?;
        ensure!(
            url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && self.address == crate::loopback::url_host_port(&url),
            "invalid Gateway address"
        );
        Ok(url)
    }

    async fn dial(
        &self,
        tls: &tls::Client,
        release: &str,
        secret: &str,
        id: Option<&str>,
    ) -> Result<(Socket, Instant)> {
        let mut endpoint = self.endpoint()?;
        endpoint.set_path(if id.is_some() { PATH } else { PAIR });
        let host = match endpoint.host().context("no Gateway host")? {
            url::Host::Domain(d) => d.to_owned(),
            url::Host::Ipv4(ip) => ip.to_string(),
            url::Host::Ipv6(ip) => ip.to_string(),
        };
        let stream = tls.connect(host, endpoint.port_or_known_default().unwrap()).await?;
        let (end, pin) = tls::inspect(
            stream.get_ref().1.peer_certificates().context("no Gateway certificate")?,
        )?;
        ensure!(self.pins.contains(&pin), "Gateway public key pin mismatch");
        let expiry = Instant::now() + tls::lifetime(end)?;
        let mut req = endpoint.as_str().into_client_request()?;
        let h = req.headers_mut();
        h.insert(SEC_WEBSOCKET_PROTOCOL, PROTOCOL.parse()?);
        h.insert(VERSION_HEADER, release.parse()?);
        if let Some(id) = id {
            h.insert(SERVER_HEADER, id.parse()?);
        }
        let mut auth = axum::http::HeaderValue::from_str(&format!("Bearer {secret}"))?;
        auth.set_sensitive(true);
        h.insert("authorization", auth);
        let (socket, _) = client_async_with_config(req, stream, Some(buffers())).await?;
        Ok((socket, expiry))
    }

    async fn pairing_socket(&self, tls: &tls::Client, token: &str) -> Result<(Socket, Preview)> {
        let (mut socket, _) = self.dial(tls, WORKSPACE_VERSION, token, None).await?;
        let preview = receive(&mut socket).await?;
        Ok((socket, preview))
    }

    pub async fn preview(&self, tls: &tls::Client, token: &str) -> Result<Preview> {
        timeout(HANDSHAKE, async {
            let (mut socket, preview) = self.pairing_socket(tls, token).await?;
            socket.close(None).await?;
            Ok(preview)
        })
        .await?
    }

    pub async fn register(
        &self,
        tls: &tls::Client,
        token: &str,
        approved: &Preview,
        name: String,
    ) -> Result<Connection> {
        timeout(HANDSHAKE, async {
            let (mut socket, preview) = self.pairing_socket(tls, token).await?;
            if &preview != approved {
                return Err(crate::error::ServerError::conflict(
                    "The Gateway account or audit notice changed. Review the connection again.",
                )
                .into());
            }
            // The permanent secret never passes through the browser or the pairing service.
            let secret = random_token_b64url();
            let request =
                Register { name: name.clone(), credential_hash: sha256_b64url(secret.as_bytes()) };
            send_json(&mut socket, &request).await?;
            let id = match receive(&mut socket).await? {
                Registered::Connected(id) if is_uuid_lower(&id) => id,
                Registered::Duplicate => {
                    return Err(crate::error::ServerError::conflict(
                        "That server name is in use. Choose another name and get a new token.",
                    )
                    .into());
                }
                _ => bail!("pairing rejected"),
            };
            Ok(Connection { destination: self.clone(), name, email: preview.email, id, secret })
        })
        .await?
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Connection {
    pub destination: Destination,
    pub id: String,
    pub name: String,
    pub email: String,
    pub secret: String,
}

pub(super) struct Connector {
    connection: Connection,
    tls: tls::Client,
    state: watch::Sender<&'static str>,
}

pub(super) fn rejection(error: &anyhow::Error) -> Option<StatusCode> {
    match error.downcast_ref::<tokio_tungstenite::tungstenite::Error>() {
        Some(tokio_tungstenite::tungstenite::Error::Http(r)) => Some(r.status()),
        _ => None,
    }
}

impl Connector {
    pub fn new(
        connection: Connection,
        tls: tls::Client,
        state: watch::Sender<&'static str>,
    ) -> Result<Self> {
        connection.destination.endpoint()?;
        ensure!(
            is_uuid_lower(&connection.id) && is_base64url_43(&connection.secret),
            "invalid server credential"
        );
        Ok(Self { connection, tls, state })
    }

    pub async fn run(self, router: Router, shutdown: CancellationToken) {
        let mut delay = 1;
        loop {
            let start = Instant::now();
            tokio::select! {
                _ = shutdown.cancelled() => return,
                result = self.connect(router.clone(), WORKSPACE_VERSION) => {
                    let status = match result.as_ref().err().and_then(rejection) {
                        Some(StatusCode::UPGRADE_REQUIRED) => "outdated",
                        Some(StatusCode::FORBIDDEN) => "revoked",
                        _ => "reconnecting",
                    };
                    self.state.send_replace(status);
                    if status != "reconnecting" { return; }
                }
            }
            if start.elapsed() > Duration::from_secs(60) {
                delay = 1;
            }
            let jitter = getrandom::u32().unwrap_or_default() % 1000;
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(delay * 1000 + jitter as u64)) => {}
            }
            delay = (delay * 2).min(60);
        }
    }

    pub(super) async fn connect(&self, router: Router, release: &str) -> Result<()> {
        let c = &self.connection;
        let (socket, expiry) =
            timeout(HANDSHAKE, c.destination.dial(&self.tls, release, &c.secret, Some(&c.id)))
                .await??;
        let io = binary(socket);
        let state = self.state.clone();
        let mut online = state.subscribe();
        let service = hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
            if req.uri().path() == READY {
                state.send_replace("connected");
            }
            router.clone().call(req.map(Body::new))
        });
        let mut builder = server::Builder::new(TokioExecutor::new());
        // The Gateway can detect a dead peer, but only this side can dial
        // again. A lost network may never deliver the Gateway's close frame.
        builder
            .timer(TokioTimer::new())
            .keep_alive_interval(HEARTBEAT)
            .keep_alive_timeout(HANDSHAKE)
            .max_concurrent_streams(32)
            .max_header_list_size(16 * 1024)
            .max_send_buf_size(64 * 1024)
            .enable_connect_protocol();
        let deadline = async {
            // HTTP/2 heartbeats start after the connection preface.
            let ready_by = expiry.min(Instant::now() + HANDSHAKE);
            tokio::time::timeout_at(ready_by, online.wait_for(|s| *s == "connected"))
                .await
                .context("missing Gateway readiness probe")??;
            sleep_until(expiry).await;
            bail!("certificate expired")
        };
        tokio::select! {
            result = deadline => result,
            result = builder.serve_connection(TokioIo::new(io), service) => Ok(result?),
        }
    }
}

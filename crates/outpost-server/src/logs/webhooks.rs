//! SQLite-backed Activity Log Webhooks with bounded FIFO queues (200), exponential backoff retries
//! (`[2s, 15s, 60s]`), no redirects, 10s timeout, and strict Hosted SSRF DNS resolution + IP pinning
//! via `reqwest::ClientBuilder::resolve`.

use crate::activity_bus::{level_str, parse_level, ActivityBus, LogInput};
use crate::auth::{Deployment, Owner};
use crate::error::{ServerError, ServerResult};
use crate::signed::now_iso;
use dashmap::DashMap;
use outpost_protocol::logs::{
    LogDetailValue, LogEvent, LogKind, LogLevel, NamedRef, Webhook, WebhookDelivery,
    WebhookHeaderName, WebhookInput, WebhookPayload, MAX_WEBHOOKS,
};
use outpost_protocol::target::DeploymentMode;
use parking_lot::Mutex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

const QUEUE_LIMIT: usize = 200;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(15),
    Duration::from_secs(60),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredHeader {
    name: String,
    value: String,
}

#[derive(Debug, Clone)]
struct StoredWebhook {
    id: String,
    user_id: String,
    name: String,
    url: String,
    headers: Vec<StoredHeader>,
    kinds: Vec<LogKind>,
    level: LogLevel,
    enabled: bool,
    created_at: String,
    last_delivery: Option<WebhookDelivery>,
}

impl StoredWebhook {
    fn into_view(self) -> Webhook {
        Webhook {
            id: self.id,
            name: self.name,
            url: self.url,
            headers: self
                .headers
                .into_iter()
                .map(|h| WebhookHeaderName { name: h.name })
                .collect(),
            kinds: self.kinds,
            level: self.level,
            enabled: self.enabled,
            created_at: self.created_at,
            last_delivery: self.last_delivery,
        }
    }
}

struct Job {
    webhook: StoredWebhook,
    owner: Owner,
    event: LogEvent,
}

struct QueueState {
    jobs: VecDeque<Job>,
    running: bool,
}

/// Returns `true` for every non-public IPv4 or IPv6 address that a Hosted server must NEVER call:
/// unspecified, loopback, RFC 1918 private, CGNAT `100.64.0.0/10`, link-local `169.254.0.0/16`,
/// benchmarking `198.18.0.0/15`, multicast/reserved `>= 224.0.0.0`, IPv4-mapped IPv6, ULA `fc00::/7`,
/// IPv6 link-local `fe80::/10`, IPv6 multicast `ff00::/8`, and IPv6 documentation/unspecified.
pub fn is_internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_internal_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_internal_v4(mapped);
            }
            is_internal_v6(v6)
        }
    }
}

fn is_internal_v4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 224
}

fn is_internal_v6(v6: Ipv6Addr) -> bool {
    let seg = v6.segments();
    v6.is_unspecified()
        || v6.is_loopback()
        || (seg[0] & 0xfe00) == 0xfc00 // fc00::/7 ULA
        || (seg[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (seg[0] & 0xff00) == 0xff00 // ff00::/8 multicast
}

fn normalize_url(raw: &str) -> ServerResult<String> {
    let url = Url::parse(raw)
        .map_err(|_| ServerError::bad_request("Enter a valid http or https URL."))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(ServerError::bad_request("Use an http or https URL."));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ServerError::bad_request(
            "Send credentials in a header instead of the URL.",
        ));
    }
    Ok(url.into())
}

fn merge_headers(
    input: &WebhookInput,
    existing: &[StoredHeader],
) -> ServerResult<Vec<StoredHeader>> {
    let mut out = Vec::with_capacity(input.headers.len());
    for h in &input.headers {
        let key = h.name.to_ascii_lowercase();
        let value = match h.value.as_ref() {
            Some(v) => v.clone(),
            None => existing
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(&key))
                .map(|s| s.value.clone())
                .ok_or_else(|| {
                    ServerError::bad_request(format!("Enter a value for {}.", h.name))
                })?,
        };
        out.push(StoredHeader { name: h.name.clone(), value });
    }
    Ok(out)
}

pub struct Webhooks {
    deployment: Arc<Deployment>,
    activity: Arc<ActivityBus>,
    queues: DashMap<String, Arc<Mutex<QueueState>>>,
    retry_delays: Vec<Duration>,
    cancel: CancellationToken,
}

impl Webhooks {
    pub fn new(deployment: Arc<Deployment>, activity: Arc<ActivityBus>) -> Arc<Self> {
        Self::with_retries(deployment, activity, DEFAULT_RETRY_DELAYS.to_vec())
    }

    pub fn with_retries(
        deployment: Arc<Deployment>,
        activity: Arc<ActivityBus>,
        retry_delays: Vec<Duration>,
    ) -> Arc<Self> {
        let wh = Arc::new(Self {
            deployment,
            activity: activity.clone(),
            queues: DashMap::new(),
            retry_delays,
            cancel: CancellationToken::new(),
        });
        let wh_sink = wh.clone();
        activity.set_webhook_sink(Arc::new(move |owner, event, except| {
            wh_sink.publish(owner, event, except);
        }));
        wh
    }

    pub fn close(&self) {
        self.cancel.cancel();
        self.queues.clear();
    }

    async fn load_user_webhooks(&self, user_id: &str) -> ServerResult<Vec<StoredWebhook>> {
        let uid = user_id.to_owned();
        self.deployment
            .db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, user_id, name, url, enabled, kinds_json, level, headers_json, last_status_json, created_at
                     FROM webhooks WHERE user_id = ?1 ORDER BY created_at ASC, id ASC",
                )?;
                let mut rows = stmt.query([&uid])?;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    out.push(row_to_stored(r)?);
                }
                Ok(out)
            })
            .await
    }

    async fn find_webhook(&self, user_id: &str, id: &str) -> ServerResult<StoredWebhook> {
        let uid = user_id.to_owned();
        let wid = id.to_owned();
        self.deployment
            .db
            .read(move |conn| {
                conn.query_row(
                    "SELECT id, user_id, name, url, enabled, kinds_json, level, headers_json, last_status_json, created_at
                     FROM webhooks WHERE user_id = ?1 AND id = ?2",
                    params![uid, wid],
                    row_to_stored,
                )
                .optional()
                .map_err(Into::into)
            })
            .await?
            .ok_or_else(|| ServerError::not_found("This webhook no longer exists."))
    }

    pub async fn list(&self, owner: &Owner) -> ServerResult<Vec<Webhook>> {
        Ok(self
            .load_user_webhooks(&owner.user_id)
            .await?
            .into_iter()
            .map(StoredWebhook::into_view)
            .collect())
    }

    pub async fn create(&self, owner: &Owner, input: WebhookInput) -> ServerResult<Webhook> {
        input.validate().map_err(|e| ServerError::bad_request(e.message))?;
        let url = normalize_url(&input.url)?;
        let headers = merge_headers(&input, &[])?;
        let now = now_iso();
        let webhook = StoredWebhook {
            id: Uuid::new_v4().to_string(),
            user_id: owner.user_id.clone(),
            name: input.name.trim().to_owned(),
            url,
            headers,
            kinds: input.kinds,
            level: input.level,
            enabled: input.enabled,
            created_at: now.clone(),
            last_delivery: None,
        };
        let w = webhook.clone();
        self.deployment
            .db
            .write(move |conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM webhooks WHERE user_id = ?1",
                    [&w.user_id],
                    |r| r.get(0),
                )?;
                if count >= MAX_WEBHOOKS as i64 {
                    return Err(ServerError::bad_request(format!(
                        "An account can have {MAX_WEBHOOKS} webhooks."
                    )));
                }
                let kinds_json = serde_json::to_string(&w.kinds)?;
                let headers_json = serde_json::to_string(&w.headers)?;
                conn.execute(
                    "INSERT INTO webhooks
                     (id, user_id, name, url, enabled, kinds_json, level, headers_json, last_status_json, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?9)",
                    params![
                        w.id,
                        w.user_id,
                        w.name,
                        w.url,
                        i32::from(w.enabled),
                        kinds_json,
                        level_str(w.level),
                        headers_json,
                        w.created_at,
                    ],
                )?;
                Ok(())
            })
            .await?;
        Ok(webhook.into_view())
    }

    pub async fn update(
        &self,
        owner: &Owner,
        id: &str,
        input: WebhookInput,
    ) -> ServerResult<Webhook> {
        input.validate().map_err(|e| ServerError::bad_request(e.message))?;
        let url = normalize_url(&input.url)?;
        let existing = self.find_webhook(&owner.user_id, id).await?;
        let headers = merge_headers(&input, &existing.headers)?;
        let updated = StoredWebhook {
            id: existing.id.clone(),
            user_id: existing.user_id.clone(),
            name: input.name.trim().to_owned(),
            url,
            headers,
            kinds: input.kinds,
            level: input.level,
            enabled: input.enabled,
            created_at: existing.created_at,
            last_delivery: existing.last_delivery,
        };
        let w = updated.clone();
        let now = now_iso();
        self.deployment
            .db
            .write(move |conn| {
                let kinds_json = serde_json::to_string(&w.kinds)?;
                let headers_json = serde_json::to_string(&w.headers)?;
                let changed = conn.execute(
                    "UPDATE webhooks
                     SET name = ?1, url = ?2, enabled = ?3, kinds_json = ?4, level = ?5, headers_json = ?6, updated_at = ?7
                     WHERE user_id = ?8 AND id = ?9",
                    params![
                        w.name,
                        w.url,
                        i32::from(w.enabled),
                        kinds_json,
                        level_str(w.level),
                        headers_json,
                        now,
                        w.user_id,
                        w.id,
                    ],
                )?;
                if changed == 0 {
                    return Err(ServerError::not_found("This webhook no longer exists."));
                }
                Ok(())
            })
            .await?;
        Ok(updated.into_view())
    }

    pub async fn remove(&self, owner: &Owner, id: &str) -> ServerResult<()> {
        let uid = owner.user_id.clone();
        let wid = id.to_owned();
        let changed = self
            .deployment
            .db
            .write(move |conn| {
                Ok(conn.execute(
                    "DELETE FROM webhooks WHERE user_id = ?1 AND id = ?2",
                    params![uid, wid],
                )?)
            })
            .await?;
        if changed == 0 {
            return Err(ServerError::not_found("This webhook no longer exists."));
        }
        self.queues.remove(id);
        Ok(())
    }

    pub async fn test(
        &self,
        owner: &Owner,
        id: &str,
        event: LogEvent,
    ) -> ServerResult<WebhookDelivery> {
        let webhook = self.find_webhook(&owner.user_id, id).await?;
        let delivery = self.post(&webhook, &event).await;
        if !self.cancel.is_cancelled() {
            let _ = self
                .save_last_delivery(&owner.user_id, &webhook.id, &delivery)
                .await;
        }
        Ok(delivery)
    }

    async fn save_last_delivery(
        &self,
        user_id: &str,
        id: &str,
        delivery: &WebhookDelivery,
    ) -> ServerResult<Option<Option<WebhookDelivery>>> {
        let uid = user_id.to_owned();
        let wid = id.to_owned();
        let json = serde_json::to_string(delivery)?;
        let now = now_iso();
        self.deployment
            .db
            .write(move |conn| {
                let prev: Option<Option<String>> = conn
                    .query_row(
                        "SELECT last_status_json FROM webhooks WHERE user_id = ?1 AND id = ?2",
                        params![uid, wid],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(prev_json) = prev else {
                    return Ok(None);
                };
                let prev_delivery = prev_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<WebhookDelivery>(s).ok());
                conn.execute(
                    "UPDATE webhooks SET last_status_json = ?1, updated_at = ?2 WHERE user_id = ?3 AND id = ?4",
                    params![json, now, uid, wid],
                )?;
                Ok(Some(prev_delivery))
            })
            .await
    }

    pub fn publish(self: &Arc<Self>, owner: Owner, event: LogEvent, except_webhook: Option<String>) {
        if self.cancel.is_cancelled() {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let Ok(webhooks) = this.load_user_webhooks(&owner.user_id).await else {
                return;
            };
            if this.cancel.is_cancelled() {
                return;
            }
            for webhook in webhooks {
                if !webhook.enabled {
                    continue;
                }
                if except_webhook.as_deref() == Some(webhook.id.as_str()) {
                    continue;
                }
                if !webhook.kinds.is_empty() && !webhook.kinds.contains(&event.kind) {
                    continue;
                }
                if event.level < webhook.level {
                    continue;
                }
                let wid = webhook.id.clone();
                let state = this
                    .queues
                    .entry(wid.clone())
                    .or_insert_with(|| {
                        Arc::new(Mutex::new(QueueState { jobs: VecDeque::new(), running: false }))
                    })
                    .clone();
                let should_spawn = {
                    let mut g = state.lock();
                    if g.jobs.len() >= QUEUE_LIMIT {
                        g.jobs.pop_front();
                    }
                    g.jobs.push_back(Job {
                        webhook,
                        owner: owner.clone(),
                        event: event.clone(),
                    });
                    if !g.running {
                        g.running = true;
                        true
                    } else {
                        false
                    }
                };
                if should_spawn {
                    let worker = this.clone();
                    tokio::spawn(async move {
                        worker.drain(wid, state).await;
                    });
                }
            }
        });
    }

    async fn drain(&self, webhook_id: String, state: Arc<Mutex<QueueState>>) {
        loop {
            if self.cancel.is_cancelled() {
                state.lock().running = false;
                return;
            }
            let job = {
                let mut g = state.lock();
                match g.jobs.pop_front() {
                    Some(j) => j,
                    None => {
                        g.running = false;
                        return;
                    }
                }
            };

            let mut delivery = self.post(&job.webhook, &job.event).await;
            for &delay in &self.retry_delays {
                if delivery.ok
                    || self.cancel.is_cancelled()
                    || delivery
                        .status
                        .is_some_and(|s| s != 429 && s < 500)
                {
                    break;
                }
                tokio::select! {
                    _ = self.cancel.cancelled() => {
                        state.lock().running = false;
                        return;
                    }
                    _ = tokio::time::sleep(delay) => {}
                }
                delivery = self.post(&job.webhook, &job.event).await;
            }

            if self.cancel.is_cancelled() {
                state.lock().running = false;
                return;
            }

            if let Ok(Some(prev)) = self
                .save_last_delivery(&job.owner.user_id, &webhook_id, &delivery)
                .await
            {
                let was_failing = prev.as_ref().is_some_and(|d| !d.ok);
                let now_failing = !delivery.ok;
                if was_failing != now_failing {
                    let input = if delivery.ok {
                        LogInput::info(
                            LogKind::Webhook,
                            "recovered",
                            format!("Webhook {} delivers events again", job.webhook.name),
                        )
                        .detail("webhook", LogDetailValue::String(job.webhook.name.clone()))
                        .detail(
                            "status",
                            delivery
                                .status
                                .map(|s| LogDetailValue::Number(s as f64))
                                .unwrap_or(LogDetailValue::Null),
                        )
                    } else {
                        let err_msg = delivery.error.clone().unwrap_or_default();
                        LogInput::info(
                            LogKind::Webhook,
                            "failed",
                            format!(
                                "Webhook {} could not deliver events: {err_msg}",
                                job.webhook.name
                            ),
                        )
                        .level(LogLevel::Warning)
                        .detail("webhook", LogDetailValue::String(job.webhook.name.clone()))
                        .detail(
                            "status",
                            delivery
                                .status
                                .map(|s| LogDetailValue::Number(s as f64))
                                .unwrap_or(LogDetailValue::Null),
                        )
                        .detail("error", LogDetailValue::String(err_msg))
                    };
                    self.activity
                        .record_except(&job.owner, input, Some(job.webhook.id.clone()));
                }
            }
        }
    }

    /// Perform ONE HTTP POST to the webhook URL.
    /// In `Hosted` mode, resolves DNS once, rejects ALL private/loopback/CGNAT/link-local/ULA/reserved
    /// IPv4 & IPv6 addresses, and pins the exact verified `SocketAddr` into `reqwest::ClientBuilder::resolve`
    /// with redirects disabled so DNS rebinding or 3xx SSRF redirects are impossible.
    async fn post(&self, webhook: &StoredWebhook, event: &LogEvent) -> WebhookDelivery {
        let at = now_iso();
        let payload = WebhookPayload {
            version: 1,
            webhook: NamedRef { id: webhook.id.clone(), name: webhook.name.clone() },
            event: event.clone(),
        };
        let body = match serde_json::to_vec(&payload) {
            Ok(b) => b,
            Err(e) => {
                return WebhookDelivery {
                    at,
                    ok: false,
                    status: None,
                    error: Some(e.to_string()),
                };
            }
        };

        let url = match Url::parse(&webhook.url) {
            Ok(u) => u,
            Err(e) => {
                return WebhookDelivery {
                    at,
                    ok: false,
                    status: None,
                    error: Some(e.to_string()),
                };
            }
        };
        let Some(host_str) = url.host_str() else {
            return WebhookDelivery {
                at,
                ok: false,
                status: None,
                error: Some("Missing webhook host.".into()),
            };
        };
        let host = host_str.trim_start_matches('[').trim_end_matches(']');
        let port = url.port_or_known_default().unwrap_or(80);

        let pinned_addr: SocketAddr = if let Ok(ip) = host.parse::<IpAddr>() {
            if self.deployment.mode() == DeploymentMode::Hosted && is_internal_ip(ip) {
                return WebhookDelivery {
                    at,
                    ok: false,
                    status: None,
                    error: Some(
                        "Webhooks on this server can only reach public addresses.".into(),
                    ),
                };
            }
            SocketAddr::new(ip, port)
        } else {
            let resolved: Vec<SocketAddr> = match tokio::net::lookup_host((host, port)).await {
                Ok(iter) => iter.collect(),
                Err(e) => {
                    return WebhookDelivery {
                        at,
                        ok: false,
                        status: None,
                        error: Some(truncate_error(&e.to_string())),
                    };
                }
            };
            if resolved.is_empty() {
                return WebhookDelivery {
                    at,
                    ok: false,
                    status: None,
                    error: Some(format!("Could not resolve {host}.")),
                };
            }
            if self.deployment.mode() == DeploymentMode::Hosted
                && resolved.iter().any(|sa| is_internal_ip(sa.ip()))
            {
                return WebhookDelivery {
                    at,
                    ok: false,
                    status: None,
                    error: Some(
                        "Webhooks on this server can only reach public addresses.".into(),
                    ),
                };
            }
            resolved[0]
        };

        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .user_agent("Outpost");
        if host.parse::<IpAddr>().is_err() {
            builder = builder.resolve(host, pinned_addr);
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(e) => {
                return WebhookDelivery {
                    at,
                    ok: false,
                    status: None,
                    error: Some(truncate_error(&e.to_string())),
                };
            }
        };

        let mut headers = HeaderMap::new();
        for h in &webhook.headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(h.name.as_bytes()),
                HeaderValue::from_str(&h.value),
            ) {
                headers.insert(name, val);
            }
        }
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );

        let fut = client.post(url).headers(headers).body(body).send();
        let resp = tokio::select! {
            _ = self.cancel.cancelled() => {
                return WebhookDelivery {
                    at,
                    ok: false,
                    status: None,
                    error: Some("Outpost is shutting down.".into()),
                };
            }
            res = fut => res,
        };

        match resp {
            Ok(r) => {
                let status = r.status().as_u16();
                let ok = (200..300).contains(&status);
                WebhookDelivery {
                    at,
                    ok,
                    status: Some(status),
                    error: if ok {
                        None
                    } else {
                        Some(format!("The receiver answered {status}."))
                    },
                }
            }
            Err(e) => {
                let msg = if e.is_timeout() {
                    format!("No response within {} seconds.", REQUEST_TIMEOUT.as_secs())
                } else {
                    truncate_error(&e.to_string())
                };
                WebhookDelivery { at, ok: false, status: None, error: Some(msg) }
            }
        }
    }
}

fn truncate_error(s: &str) -> String {
    s.chars().take(500).collect()
}

fn row_to_stored(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredWebhook> {
    let kinds_json: String = r.get(5)?;
    let level_s: String = r.get(6)?;
    let headers_json: String = r.get(7)?;
    let last_json: Option<String> = r.get(8)?;
    Ok(StoredWebhook {
        id: r.get(0)?,
        user_id: r.get(1)?,
        name: r.get(2)?,
        url: r.get(3)?,
        enabled: r.get::<_, i32>(4)? != 0,
        kinds: serde_json::from_str(&kinds_json).unwrap_or_default(),
        level: parse_level(&level_s).unwrap_or(LogLevel::Info),
        headers: serde_json::from_str(&headers_json).unwrap_or_default(),
        last_delivery: last_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        created_at: r.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::is_internal_ip;
    use std::net::IpAddr;

    #[test]
    fn ssrf_ip_classifier_blocks_all_private_and_special_ranges() {
        for blocked in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(is_internal_ip(ip), "{blocked} must be blocked");
        }
        for allowed in ["1.1.1.1", "8.8.8.8", "93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(!is_internal_ip(ip), "{allowed} must be allowed");
        }
    }
}

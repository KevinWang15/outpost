//! Browser login and remote requests for one account. Only completed, explicitly remembered logins
//! reach platform storage. Browser state and the verifier stay in memory.
use futures_util::{StreamExt, stream};
use outpost_client::{
    ServiceError,
    activity::{self, Feed, Status},
    api::{self, Call, Credential},
    auth::{self, SessionChoice},
    catalogue::{Target, newest_first, parse_sessions, parse_targets},
    creation,
    error::Result,
    types::{BoxFuture, DesktopLaunch, PaneHost, RecentEntry, Scrollback, SessionRef},
    workspace::{self, Workspace},
};
use std::sync::Arc;
use web_time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct SignIn {
    client: reqwest::Client,
    origin: String,
    state: String,
    verifier: String,
    pub url: String,
    started: Instant,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl SignIn {
    pub async fn start(address: String) -> Result<Self> {
        let client = api::client()?;
        let origin = api::resolve_server_address(&client, &address).await?;
        let state = auth::random_proof();
        let verifier = auth::random_proof();
        let call = api::authorization_call(&state, &verifier, None);
        let answer = api::send(&client, &origin, None, &call).await?;
        let url = api::approval_url(&origin, answer)?;
        Ok(Self {
            client,
            origin,
            state,
            verifier,
            url,
            started: Instant::now(),
        })
    }

    // A callback for a different request must not cancel the real sign-in.
    pub fn code(&self, link: &str) -> Option<String> {
        let (state, code) = auth::parse_login_callback(link).ok()?;
        (state == self.state).then_some(code)
    }

    pub fn expired(&self) -> bool {
        self.started.elapsed() >= auth::AUTHORIZATION_LIFETIME
    }

    pub async fn finish(self, code: String) -> Result<Arc<Account>> {
        if code == "denied" {
            return Err(ServiceError::new("Sign-in cancelled."));
        }
        if self.expired() {
            return Err(ServiceError::new("Sign-in expired. Connect again."));
        }
        let login =
            api::exchange(&self.client, &self.origin, &code, &self.verifier, now_ms()).await?;
        Ok(Account::new(self.client, &self.origin, login, None))
    }
}

#[derive(Clone)]
pub struct Account {
    client: reqwest::Client,
    workspace: Workspace,
    scrollback: u32,
}

#[derive(Default)]
pub struct Catalogue {
    pub targets: Vec<Target>,
    pub sessions: Vec<SessionChoice>,
    pub activity: std::collections::HashMap<String, Status>,
    pub errors: Vec<String>,
}

impl Account {
    fn new(
        client: reqwest::Client,
        origin: &str,
        login: Credential,
        selected: Option<&str>,
    ) -> Arc<Self> {
        let mut all = Workspace::all(origin, Arc::new(login));
        let index = selected
            .and_then(|id| {
                all.iter()
                    .position(|w| w.server.as_ref().is_some_and(|s| s.id == id))
            })
            .or_else(|| all.iter().position(|w| w.unavailable().is_none()))
            .unwrap_or(0);
        Arc::new(Self {
            client,
            workspace: all.swap_remove(index),
            scrollback: outpost_protocol::terminal::DEFAULT_SCROLLBACK,
        })
    }

    pub fn record(&self) -> serde_json::Value {
        let mut record =
            serde_json::json!({"origin":self.server(), "credential":&*self.workspace.credential});
        if let Some(server) = &self.workspace.server {
            record["selectedServer"] = server.id.clone().into();
        }
        record
    }

    pub fn workspaces(&self) -> Vec<Arc<Self>> {
        Workspace::all(self.server(), self.workspace.credential.clone())
            .into_iter()
            .map(|workspace| {
                Arc::new(Self {
                    workspace,
                    ..self.clone()
                })
            })
            .collect()
    }

    pub async fn refreshed(&self) -> Result<Option<Arc<Self>>> {
        let saved = &*self.workspace.credential;
        if saved.gateway.is_none() {
            return Ok(None);
        }
        let gateway = workspace::check(&self.client, self.server(), saved).await?;
        if gateway == saved.gateway {
            return Ok(None);
        }
        let selected = self.workspace.server.as_ref().map(|s| s.id.as_str());
        Ok(Some(Self::new(
            self.client.clone(),
            self.server(),
            Credential {
                gateway,
                ..saved.clone()
            },
            selected,
        )))
    }

    pub fn restore(encoded: &str) -> Option<Arc<Self>> {
        Self::from_record(serde_json::from_str(encoded).ok()?)
    }

    pub fn from_record(mut value: serde_json::Value) -> Option<Arc<Self>> {
        let origin = auth::server_origin(value["origin"].as_str()?).ok()?;
        let login: Credential = serde_json::from_value(value["credential"].take()).ok()?;
        if !login.valid_at(now_ms()) {
            return None;
        }
        Some(Self::new(
            api::client().ok()?,
            &origin,
            login,
            value["selectedServer"].as_str(),
        ))
    }

    pub fn with_history(&self, lines: u32) -> Arc<Self> {
        Arc::new(Self {
            scrollback: lines,
            ..self.clone()
        })
    }
    pub fn same_account(&self, other: &Self) -> bool {
        self.server() == other.server()
            && self.workspace.credential.account.id == other.workspace.credential.account.id
    }
    pub(crate) fn available(&self) -> bool {
        self.workspace.unavailable().is_none() && self.valid()
    }
    pub fn same_workspace(&self, other: &Self) -> bool {
        self.same_account(other) && self.workspace.key == other.workspace.key
    }
    pub fn owns_key(&self, key: &str) -> bool {
        auth::saved_session(key).is_some_and(|s| {
            s.account_id == self.workspace.credential.account.id
                && self
                    .workspace
                    .credential
                    .owns_server(self.server(), &s.server)
        })
    }
    pub fn valid(&self) -> bool {
        self.workspace.credential.valid_at(now_ms())
    }
    pub fn name(&self) -> &str {
        self.workspace
            .server
            .as_ref()
            .map_or(&self.workspace.credential.account.name, |s| &s.name)
    }
    pub fn server(&self) -> &str {
        &self.workspace.origin
    }
    pub fn is_gateway(&self) -> bool {
        self.workspace.credential.gateway.is_some()
    }
    pub fn subtitle(&self) -> String {
        let status = match &self.workspace.server {
            Some(s) if !s.acknowledged => "Review access",
            Some(s) if !s.online => "Offline",
            Some(_) => &self.workspace.credential.account.name,
            None => return self.server().to_owned(),
        };
        format!("{status} · {}", self.server())
    }
    pub fn review(&self) -> Option<(&'static str, &str)> {
        match &self.workspace.server {
            Some(s) if !s.acknowledged => Some(("Review access", &self.workspace.key)),
            None if self.is_gateway() => Some(("Pair a server", self.server())),
            _ => None,
        }
    }

    pub async fn logout(&self) -> Result<()> {
        #[cfg(target_family = "wasm")]
        if self.is_sample() {
            return Ok(());
        }
        api::send(
            &self.client,
            self.server(),
            Some(&self.workspace.credential.token),
            &Call::post("/logout"),
        )
        .await
        .map(drop)
    }

    pub(crate) async fn request(&self, call: Call) -> Result<Option<serde_json::Value>> {
        #[cfg(target_family = "wasm")]
        if self.is_sample() {
            return crate::web::sample_request(call);
        }
        if self.workspace.credential.expires_at <= now_ms() {
            return Err(ServiceError::new("Your sign-in expired. Sign in again."));
        }
        self.workspace.request(&self.client, &call).await
    }

    pub fn chat(&self) -> Result<outpost_client::chat::Chat> {
        #[cfg(target_family = "wasm")]
        if self.is_sample() {
            return Err(ServiceError::new("Connect to a server to use Chat."));
        }
        if !self.available() {
            return Err(ServiceError::new(
                "Server unavailable. Refresh your accounts.",
            ));
        }
        outpost_client::chat::Chat::connect(&self.workspace)
    }

    pub fn remote(&self, session: &SessionRef) -> Result<outpost_client::session::RemoteSession> {
        if !self.owns_session(session) {
            return Err(ServiceError::new(
                "Sign in to the account that owns this session.",
            ));
        }
        outpost_client::session::RemoteSession::new(&session.target_id, &session.session_id)
    }

    pub fn session_key(&self, change: &activity::Change) -> String {
        change
            .session(&self.workspace.key, &self.workspace.credential.account.id)
            .key()
    }

    pub fn alert_session_key(&self, alert: &activity::UrgentAlert) -> String {
        alert
            .session(&self.workspace.key, &self.workspace.credential.account.id)
            .key()
    }

    pub async fn watch(&self, tx: async_channel::Sender<Feed>) {
        #[cfg(target_family = "wasm")]
        if self.is_sample() {
            return tx.closed().await;
        }
        let expires = Duration::from_millis(
            self.workspace
                .credential
                .expires_at
                .saturating_sub(now_ms())
                .max(0) as u64,
        );
        let watch = activity::watch(&self.client, &self.workspace, |event| {
            let tx = tx.clone();
            async move { tx.send(event).await.is_ok() }
        });
        tokio::select! {
            _ = watch => {}
            _ = tx.closed() => {}
            _ = outpost_client::runtime::sleep(expires) => {}
        }
    }

    /// Rendering a foreground banner is independent of acknowledging a completion.
    pub async fn presented(&self, id: &str) -> Result<()> {
        let path = format!("/events/{}/presented", api::encode(id));
        self.request(Call::post(path).timeout(Duration::from_secs(4)))
            .await
            .map(drop)
    }

    pub async fn catalogue(&self) -> Result<Catalogue> {
        #[cfg(target_family = "wasm")]
        if self.is_sample() {
            return Ok(crate::sample::sessions());
        }
        let targets = parse_targets(self.request(Call::get("/targets")).await?)?;
        let mut requests = stream::iter(targets.iter().cloned())
            .map(|target| async move {
                let path = format!("/targets/{}/sessions", api::encode(&target.id));
                let result = self
                    .request(Call::get(path))
                    .await
                    .and_then(|v| parse_sessions(v, &target.id));
                (target.name, result)
            })
            .buffer_unordered(4);
        let mut list = Catalogue::default();
        while let Some((machine, result)) = requests.next().await {
            match result {
                Ok(rows) => {
                    for row in rows {
                        let status = row.activity.as_ref().map(Status::from);
                        let choice = row.choice(
                            &self.workspace.key,
                            &self.workspace.credential.account.id,
                            &machine,
                        );
                        if let Some(status) = status {
                            list.activity.insert(choice.id.clone(), status);
                        }
                        list.sessions.push(choice);
                    }
                }
                Err(error) => list.errors.push(format!("{machine} · {error}")),
            }
        }
        list.sessions.sort_by(newest_first);
        drop(requests);
        list.targets = targets;
        Ok(list)
    }

    pub async fn options(&self, machine: &Target) -> Result<creation::Options> {
        creation::parse_options(self.request(creation::options_call(&machine.id)?).await?)
    }

    pub async fn create(
        &self,
        machine: Target,
        input: outpost_protocol::session::SessionInput,
        request_id: String,
    ) -> Result<SessionChoice> {
        let call = creation::create_call(&machine.id, &input, &request_id)?;
        let session = creation::created(&machine.id, self.request(call).await)?;
        Ok(session.choice(
            &self.workspace.key,
            &self.workspace.credential.account.id,
            &machine.name,
        ))
    }
}

impl outpost_client::profiles::ProfileHost for Account {
    async fn send_profile(&self, call: Call) -> Result<Option<serde_json::Value>> {
        self.request(call).await
    }
}

impl PaneHost for Account {
    fn owns_session(&self, session: &SessionRef) -> bool {
        self.workspace.owns(session)
    }
    fn launch(&self, session: SessionRef) -> BoxFuture<Result<DesktopLaunch>> {
        let account = self.clone();
        Box::pin(async move {
            if !account.owns_session(&session) {
                return Err(ServiceError::new(
                    "Sign in to the account that owns this session.",
                ));
            }
            let answer = account.request(api::launch_call(&session)).await?;
            account.workspace.launch(&session, answer)
        })
    }
    fn scrollback(&self) -> Scrollback {
        Scrollback::Lines(self.scrollback)
    }

    fn windowed_history(&self) -> bool {
        true
    }
    fn known_tool(&self, _: &str) -> Option<String> {
        None
    }
    fn remember_session(&self, _: RecentEntry) {}
    fn note_activity(&self, _: &str, _: f64) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn account_watch_stops_when_the_foreground_receiver_goes_away() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        api::install_tls();
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", server.local_addr().unwrap());
        let account = Account::restore(
            &serde_json::json!({
                "origin": origin, "credential": {
                    "account":{"id":"me","name":"Test","email":null},
                    "token": format!("op_app_{}",auth::random_proof()), "expiresAt":now_ms()+60_000
                }
            })
            .to_string(),
        )
        .unwrap();
        let (tx, rx) = async_channel::bounded(4);
        let watch = tokio::spawn(async move { account.watch(tx).await });
        tokio::time::timeout(Duration::from_secs(4), async {
            let (mut socket,_) = server.accept().await.unwrap();
            let mut request=Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let request=String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("get /api/desktop/events "));
            assert!(request.contains("authorization: bearer op_app_"));
            let event=serde_json::json!({
                "targetId":"one","targetName":"Studio","sessionId":"demo","sessionName":"测试",
                "state":"waiting","blockedKind":"auth","time":"2026-12-13T07:01:00Z"
            });
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nevent: activity\ndata: {event}\n\n").as_bytes()).await.unwrap();
            assert!(matches!(rx.recv().await.unwrap(),Feed::Connected));
            let Feed::Change{change,..}=rx.recv().await.unwrap() else {panic!("expected status")};
            assert_eq!(change.status.label(),"Needs sign-in");
            assert_eq!(change.session_name,"测试");
            drop(rx);
            // Keep the socket idle and open. Closing the UI must interrupt the read.
            watch.await.unwrap();
        }).await.unwrap();
    }

    #[test]
    fn saved_login_checks_origin_token_account_and_expiry_before_use() {
        api::install_tls();
        let mut data = serde_json::json!({
            "origin": "https://terminal.example",
            "credential": { "account": {"id": "one", "name": "Local", "email": null},
                "token": format!("op_app_{}",auth::random_proof()), "expiresAt": now_ms()+60000 }
        });
        let login = Account::restore(&data.to_string()).unwrap();
        assert_eq!(
            Account::from_record(login.record()).unwrap().name(),
            "Local"
        );
        for path in [
            "/origin",
            "/credential/token",
            "/credential/account/id",
            "/credential/expiresAt",
        ] {
            let saved = data.pointer_mut(path).unwrap().take();
            assert!(Account::restore(&data.to_string()).is_none());
            *data.pointer_mut(path).unwrap() = saved;
        }
        data["credential"]["expiresAt"] = 1.into();
        assert!(Account::restore(&data.to_string()).is_none());
    }
}

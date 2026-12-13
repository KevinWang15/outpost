//! Single-account mobile login. Only completed, explicitly remembered logins
//! reach platform storage. Browser state and the verifier stay in memory.
use futures_util::{StreamExt, stream};
use outpost_client::{
    ServiceError,
    api::{self, Call, Credential},
    auth::{self, SessionChoice},
    catalogue::{Target, newest_first, parse_sessions, parse_targets},
    creation,
    error::Result,
    types::{BoxFuture, DesktopLaunch, PaneHost, RecentEntry, Scrollback, SessionRef},
};
use std::{
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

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
        Ok(Arc::new(Account {
            client: self.client,
            origin: self.origin,
            login: Arc::new(login),
        }))
    }
}

#[derive(Clone)]
pub struct Account {
    client: reqwest::Client,
    origin: String,
    login: Arc<Credential>,
}

#[derive(Default)]
pub struct Catalogue {
    pub targets: Vec<Target>,
    pub sessions: Vec<SessionChoice>,
    pub errors: Vec<String>,
}

impl Account {
    pub fn encoded(&self) -> String {
        serde_json::json!({"origin":self.origin, "credential":&*self.login}).to_string()
    }

    pub fn restore(encoded: &str) -> Option<Arc<Self>> {
        let mut value: serde_json::Value = serde_json::from_str(encoded).ok()?;
        let origin = auth::server_origin(value["origin"].as_str()?).ok()?;
        let login: Credential = serde_json::from_value(value["credential"].take()).ok()?;
        if !login.valid_at(now_ms()) {
            return None;
        }
        Some(Arc::new(Self {
            client: api::client().ok()?,
            origin,
            login: Arc::new(login),
        }))
    }

    pub fn name(&self) -> &str {
        &self.login.account.name
    }

    pub fn server(&self) -> &str {
        &self.origin
    }

    pub async fn logout(&self) -> Result<()> {
        self.request(Call::post("/logout")).await.map(drop)
    }

    async fn request(&self, call: Call) -> Result<Option<serde_json::Value>> {
        if self.login.expires_at <= now_ms() {
            return Err(ServiceError::new("Your sign-in expired. Sign in again."));
        }
        api::send(&self.client, &self.origin, Some(&self.login.token), &call).await
    }

    pub async fn catalogue(&self) -> Result<Catalogue> {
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
                Ok(rows) => list.sessions.extend(
                    rows.into_iter()
                        .map(|row| row.choice(&self.origin, &self.login.account.id, &machine)),
                ),
                Err(error) => list.errors.push(format!("{machine} · {error}")),
            }
        }
        list.sessions.sort_by(newest_first);
        drop(requests);
        list.targets = targets;
        Ok(list)
    }

    pub async fn tools(
        &self,
        machine: &Target,
    ) -> Result<Vec<outpost_protocol::harness::HarnessId>> {
        let options =
            creation::parse_options(self.request(creation::options_call(&machine.id)?).await?)?;
        let tools: Vec<_> = options
            .tools
            .iter()
            .filter_map(|id| outpost_protocol::harness::HarnessId::from_str_id(id))
            .collect();
        if tools.is_empty() {
            return Err(ServiceError::new(
                "No coding tools available. Install a tool on this machine first.",
            ));
        }
        Ok(tools)
    }

    pub async fn create(
        &self,
        machine: Target,
        input: outpost_protocol::session::SessionInput,
        request_id: String,
    ) -> Result<SessionChoice> {
        let call = creation::create_call(&machine.id, &input, &request_id)?;
        let session = creation::created(&machine.id, self.request(call).await)?;
        Ok(session.choice(&self.origin, &self.login.account.id, &machine.name))
    }
}

impl PaneHost for Account {
    fn owns_session(&self, session: &SessionRef) -> bool {
        session.server == self.origin && session.account_id == self.login.account.id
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
            api::checked_launch(&session, answer)
        })
    }
    fn scrollback(&self) -> Scrollback {
        Scrollback::Lines(outpost_protocol::terminal::DEFAULT_SCROLLBACK)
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
    #[test]
    fn saved_login_checks_origin_token_account_and_expiry_before_use() {
        api::install_tls();
        let mut data = serde_json::json!({
            "origin": "https://terminal.example",
            "credential": { "account": {"id": "one", "name": "Local", "email": null},
                "token": format!("op_app_{}",auth::random_proof()), "expiresAt": now_ms()+60000 }
        });
        let login = Account::restore(&data.to_string()).unwrap();
        assert_eq!(Account::restore(&login.encoded()).unwrap().name(), "Local");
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

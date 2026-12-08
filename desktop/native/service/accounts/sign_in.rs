//! Browser sign-in: an authorization request with a PKCE
//! challenge, the browser opened to approve it, and the `outpost://login` link that
//! brings the code back to exchange for a login. Saving the login is the commit
//! point: an attempt can be cancelled before it, and sign-out waits for it.
use super::{
    Accounts,
    api::{self, Call},
    auth::{AUTHORIZATION_LIFETIME, Account, Entry, challenge, parse_login_callback, random_proof, valid_proof},
    logins::SavedLogin,
    now_ms,
    servers::Work,
};
use crate::service::{ServiceError, error::Result, types::SessionRef};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Arc, time::Instant};
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;

/// The most sign-ins pending at once, and sessions one waits to open.
const LIMIT: usize = 16;

/// Where an attempt is (`SignInPhase`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Phase {
    Opening,
    Waiting,
    Exchanging,
    Saving,
}

struct Attempt {
    serial: u64,
    origin: String,
    /// The account the website that opened the app is signed in to.
    account_id: Option<String>,
    /// The state the browser's link must bring back; gone once it has.
    state: Option<String>,
    verifier: String,
    /// Sessions to open once signed in, by key, in the order they were asked for.
    sessions: Vec<(String, SessionRef)>,
    phase: Phase,
    abort: CancellationToken,
    timer: AbortHandle,
    exchange: Option<Work<Option<Vec<SessionRef>>>>,
}

impl Attempt {
    fn add_session(&mut self, intent: &Entry) -> Result<()> {
        let Some(place) = &intent.session else { return Ok(()) };
        let session = SessionRef {
            server: intent.server.clone(),
            account_id: intent.account_id.clone().unwrap_or_default(),
            target_id: place.target_id.clone(),
            session_id: place.session_id.clone(),
        };
        let key = session.key();
        if self.sessions.iter().any(|(known, _)| *known == key) {
            return Ok(());
        }
        if self.sessions.len() >= LIMIT {
            return Err(ServiceError::new("Too many sessions waiting for sign-in."));
        }
        self.sessions.push((key, session));
        Ok(())
    }
}

/// A login callback already received by this app process, remembered briefly so
/// clicking "Return to Outpost Desktop" after the browser's automatic redirect
/// focuses the app instead of showing a stale-link error.
struct HandledCallback {
    state: String,
    code: String,
    recorded_at: Instant,
}

/// Pending browser sign-ins, at most one per server.
#[derive(Default)]
pub(super) struct SignIns {
    attempts: Vec<Attempt>,
    handled: VecDeque<HandledCallback>,
    /// Quitting: no more start.
    closed: bool,
}

impl SignIns {
    /// Their progress for the home view (`ServerSignInSummary`).
    pub(super) fn summary(&self) -> Vec<Value> {
        self.attempts.iter().map(|attempt| json!({ "origin": attempt.origin, "phase": attempt.phase })).collect()
    }

    fn get(&mut self, origin: &str) -> Option<&mut Attempt> {
        self.attempts.iter_mut().find(|attempt| attempt.origin == origin)
    }

    /// The attempt, while it is the server's and not cancelled.
    fn current(&mut self, origin: &str, serial: u64) -> Option<&mut Attempt> {
        self.get(origin).filter(|attempt| attempt.serial == serial && !attempt.abort.is_cancelled())
    }

    fn prune_handled(&mut self) {
        let now = Instant::now();
        while self
            .handled
            .front()
            .is_some_and(|entry| now.saturating_duration_since(entry.recorded_at) >= AUTHORIZATION_LIFETIME)
        {
            self.handled.pop_front();
        }
    }

    fn record_handled(&mut self, state: String, code: String) {
        self.prune_handled();
        if self.handled.len() >= LIMIT {
            self.handled.pop_front();
        }
        self.handled.push_back(HandledCallback { state, code, recorded_at: Instant::now() });
    }

    fn forget_handled(&mut self, state: &str, code: &str) {
        self.handled.retain(|entry| !(entry.state == state && entry.code == code));
    }

    fn was_handled(&mut self, state: &str, code: &str) -> bool {
        self.prune_handled();
        self.handled.iter().any(|entry| entry.state == state && entry.code == code)
    }
}

/// The login a code is exchanged for (`DesktopCredential`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credential {
    token: String,
    expires_at: i64,
    account: Account,
}

impl Accounts {
    /// Ask the server for a browser authorization and open the browser to approve it.
    /// A sign-in already pending for the server takes the session to open as well.
    pub(super) async fn start_sign_in(self: &Arc<Self>, intent: Entry) -> Result<()> {
        let origin = intent.server.clone();
        let started = {
            let mut state = self.state();
            if state.sign_ins.closed {
                return Ok(());
            }
            if let Some(existing) = state.sign_ins.get(&origin) {
                if intent.account_id.as_ref().is_some_and(|id| existing.account_id.as_ref() != Some(id)) {
                    return Err(ServiceError::new(
                        "Finish or cancel the pending sign-in before connecting from another account.",
                    ));
                }
                return existing.add_session(&intent);
            }
            if state.sign_ins.attempts.len() >= LIMIT {
                return Err(ServiceError::new("Finish or cancel a pending sign-in before starting another."));
            }
            let mut attempt = Attempt {
                serial: state.next_serial(),
                origin: origin.clone(),
                account_id: intent.account_id.clone(),
                state: Some(random_proof()),
                verifier: random_proof(),
                sessions: Vec::new(),
                phase: Phase::Opening,
                abort: CancellationToken::new(),
                timer: self.sign_in_timer(&origin),
                exchange: None,
            };
            attempt.add_session(&intent)?;
            let mut body = json!({ "state": attempt.state, "challenge": challenge(&attempt.verifier) });
            if let Some(account_id) = &attempt.account_id {
                body["accountId"] = json!(account_id);
            }
            let started = (attempt.serial, attempt.abort.clone(), body);
            state.sign_ins.attempts.push(attempt);
            started
        };
        self.snapshot();
        let (serial, abort, body) = started;
        let opened = async {
            let call = Call::post("/authorizations").json(body);
            let answer = abort
                .run_until_cancelled(api::send(&self.client, &origin, None, &call))
                .await
                .unwrap_or_else(|| Err(api::aborted()))?;
            let request = answer
                .as_ref()
                .and_then(|answer| answer["requestId"].as_str())
                .filter(|id| valid_proof(id))
                .ok_or_else(|| ServiceError::new("Invalid server authorization response."))?;
            if self.state().sign_ins.current(&origin, serial).is_none() {
                return Ok(());
            }
            // An origin has no path, and a request id needs no encoding.
            let url = format!("{origin}/desktop/authorize?request={request}");
            self.outbox.emit("browser", json!({ "url": url }));
            let waiting = {
                let mut state = self.state();
                match state.sign_ins.current(&origin, serial) {
                    Some(attempt) if attempt.phase == Phase::Opening => {
                        attempt.phase = Phase::Waiting;
                        true
                    }
                    _ => false,
                }
            };
            if waiting {
                self.snapshot();
            }
            Ok(())
        }
        .await;
        if let Err(error) = opened {
            if self.state().sign_ins.current(&origin, serial).is_none() {
                return Ok(());
            }
            self.finish_sign_in(&origin, serial);
            return Err(error);
        }
        Ok(())
    }

    /// An attempt not approved in time is cancelled, saying so.
    fn sign_in_timer(self: &Arc<Self>, origin: &str) -> AbortHandle {
        let (this, origin) = (Arc::downgrade(self), origin.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(AUTHORIZATION_LIFETIME).await;
            if let Some(this) = this.upgrade() {
                this.cancel_sign_in(&origin);
                let message = format!("Browser sign-in to {origin} timed out. Connect again to retry.");
                this.outbox.emit("error", json!({ "message": message }));
            }
        })
        .abort_handle()
    }

    /// Cancel the server's pending sign-in, unless it is already saving its login.
    pub(super) fn cancel_sign_in(&self, origin: &str) {
        let serial = {
            let mut state = self.state();
            match state.sign_ins.get(origin) {
                Some(attempt) if attempt.phase != Phase::Saving => {
                    attempt.abort.cancel();
                    attempt.serial
                }
                _ => return,
            }
        };
        self.finish_sign_in(origin, serial);
    }

    fn finish_sign_in(&self, origin: &str, serial: u64) {
        {
            let mut state = self.state();
            let attempts = &mut state.sign_ins.attempts;
            let Some(index) = attempts.iter().position(|a| a.origin == origin && a.serial == serial) else { return };
            attempts.remove(index).timer.abort();
        }
        self.snapshot();
    }

    /// The browser approved or refused a sign-in: exchange its code for a login, and
    /// answer the sessions it was to open. A refusal answers None.
    pub(super) async fn complete_sign_in(&self, value: &str) -> Result<Option<Vec<SessionRef>>> {
        let (proof, code) = parse_login_callback(value)?;
        let this = self.this()?;
        let exchange = {
            let mut state = self.state();
            let Some(attempt) = state.sign_ins.attempts.iter_mut().find(|a| a.state.as_ref() == Some(&proof)) else {
                if state.sign_ins.was_handled(&proof, &code) {
                    return Ok(None);
                }
                return Err(ServiceError::new("This app sign-in is no longer pending. Connect the server again."));
            };
            if code == "denied" {
                let origin = attempt.origin.clone();
                state.sign_ins.record_handled(proof, code);
                drop(state);
                self.cancel_sign_in(&origin);
                return Ok(None);
            }
            attempt.state = None;
            attempt.phase = Phase::Exchanging;
            let exchange = this.exchange(attempt, proof.clone(), code.clone()).boxed().shared();
            attempt.exchange = Some(exchange.clone());
            state.sign_ins.record_handled(proof, code);
            exchange
        };
        self.snapshot();
        exchange.await
    }

    /// Exchange the code, then save the login. A login obtained but not saved is
    /// revoked; a saved login replaces and revokes the server's previous one.
    fn exchange(
        self: Arc<Self>,
        attempt: &Attempt,
        proof: String,
        code: String,
    ) -> impl Future<Output = Result<Option<Vec<SessionRef>>>> + Send + 'static {
        let (origin, serial, account_id) = (attempt.origin.clone(), attempt.serial, attempt.account_id.clone());
        let (verifier, abort) = (attempt.verifier.clone(), attempt.abort.clone());
        async move {
            let mut credential: Option<SavedLogin> = None;
            let mut saved = false;
            let code_for_cleanup = code.clone();
            let result = async {
                let call = Call::post("/token").json(json!({ "code": code, "verifier": verifier }));
                let answer = abort
                    .run_until_cancelled(api::send(&self.client, &origin, None, &call))
                    .await
                    .unwrap_or_else(|| Err(api::aborted()))?;
                let login = answer
                    .and_then(|answer| serde_json::from_value::<Credential>(answer).ok())
                    .map(|login| SavedLogin {
                        origin: origin.clone(),
                        token: login.token,
                        expires_at: login.expires_at,
                        account: login.account,
                    })
                    .filter(|login| login.valid() && login.expires_at > now_ms())
                    .ok_or_else(|| ServiceError::new("Invalid app login response."))?;
                let login = credential.insert(login).clone();
                let previous = {
                    let mut state = self.state();
                    let Some(attempt) = state.sign_ins.current(&origin, serial) else { return Ok(None) };
                    if account_id.as_ref().is_some_and(|id| *id != login.account.id) {
                        return Err(ServiceError::new(
                            "Sign in with the same browser account as the website that opened the app.",
                        ));
                    }
                    // Nothing waits between the last cancellation check and the commit.
                    attempt.timer.abort();
                    attempt.phase = Phase::Saving;
                    self.logins.get(&origin)
                };
                self.snapshot();
                self.logins.put(login.clone()).await?;
                saved = true;
                if let Some(previous) = &previous {
                    api::revoke(&self.client, &previous.origin, &previous.token);
                }
                self.accepted(&login, previous.as_ref()).await?;
                let sessions = self
                    .state()
                    .sign_ins
                    .get(&origin)
                    .map(|attempt| attempt.sessions.iter().map(|(_, session)| session.clone()).collect());
                Ok(Some(sessions.unwrap_or_default()))
            }
            .await;
            self.finish_sign_in(&origin, serial);
            if !saved {
                self.state().sign_ins.forget_handled(&proof, &code_for_cleanup);
            }
            if let Some(login) = credential.filter(|_| !saved) {
                api::revoke(&self.client, &login.origin, &login.token);
            }
            match result {
                Err(_) if abort.is_cancelled() => Ok(None),
                result => result,
            }
        }
    }

    /// Cancel the server's sign-in and wait for a login it is saving.
    pub(super) async fn stop_sign_in(&self, origin: &str) {
        let exchange = self.state().sign_ins.get(origin).and_then(|attempt| attempt.exchange.clone());
        self.cancel_sign_in(origin);
        if let Some(exchange) = exchange {
            let _ = exchange.await;
        }
    }

    /// Quitting: cancel every sign-in not already saving, and start no more.
    pub(super) fn close_sign_ins(&self) {
        let origins: Vec<String> = {
            let mut state = self.state();
            state.sign_ins.closed = true;
            state.sign_ins.attempts.iter().map(|attempt| attempt.origin.clone()).collect()
        };
        for origin in origins {
            self.cancel_sign_in(&origin);
        }
    }
}

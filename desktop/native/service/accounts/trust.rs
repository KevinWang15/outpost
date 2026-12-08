//! First-use trust in Outpost servers, kept apart from logins and
//! terminal grants. A server is trusted once a person answers its `trust` prompt;
//! prompts are refused when the app quits.
use super::{auth::server_origin, json_store::JsonStore};
use crate::service::{Outbox, ServiceError, error::Result, types::BoxFuture};
use futures_util::{FutureExt, future::Shared};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;

pub struct Trust {
    store: JsonStore<Vec<String>>,
    outbox: Outbox,
    /// The open prompt for each server, shared by everyone waiting for its answer.
    prompts: Mutex<HashMap<String, Shared<BoxFuture<Result<bool>>>>>,
    /// Who waits for each prompt's answer, by its id in the `trust` event.
    answers: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
}

impl Trust {
    pub fn new(path: PathBuf, outbox: Outbox) -> Arc<Self> {
        Arc::new(Self {
            store: JsonStore::new(path, Vec::new()),
            outbox,
            prompts: Mutex::default(),
            answers: Mutex::default(),
        })
    }

    pub async fn load(&self) -> Result<()> {
        self.store
            .load(Some("Could not read trusted server preferences."), |raw| {
                let Value::Array(items) = raw else {
                    return Err(ServiceError::new("Invalid server preferences."));
                };
                let mut servers: Vec<String> = Vec::new();
                for origin in items.iter().filter_map(Value::as_str).filter_map(|item| server_origin(item).ok()) {
                    if !servers.contains(&origin) {
                        servers.push(origin);
                    }
                }
                Ok(servers)
            })
            .await
    }

    pub fn has(&self, origin: &str) -> bool {
        self.store.read(|servers| servers.iter().any(|server| server == origin))
    }

    /// Whether the server is trusted, asking the person the first time.
    pub async fn ensure(self: &Arc<Self>, value: &str) -> Result<bool> {
        let origin = server_origin(value)?;
        if self.has(&origin) {
            return Ok(true);
        }
        let prompt = self
            .prompts
            .lock()
            .unwrap()
            .entry(origin.clone())
            .or_insert_with(|| {
                let trust = self.clone();
                async move {
                    let accepted = trust.prompt(&origin).await;
                    let result =
                        if accepted { trust.set_trusted(&origin, true).await.map(|()| true) } else { Ok(false) };
                    trust.prompts.lock().unwrap().remove(&origin);
                    result
                }
                .boxed()
                .shared()
            })
            .clone();
        prompt.await
    }

    pub async fn forget(&self, origin: &str) -> Result<()> {
        self.set_trusted(origin, false).await
    }

    /// The person answered prompt `id`.
    pub fn answer(&self, id: u64, answer: bool) {
        if let Some(waiting) = self.answers.lock().unwrap().remove(&id) {
            let _ = waiting.send(answer);
        }
    }

    /// Quitting: every open prompt is refused.
    pub fn refuse_all(&self) {
        for (_, waiting) in self.answers.lock().unwrap().drain() {
            let _ = waiting.send(false);
        }
    }

    async fn prompt(&self, origin: &str) -> bool {
        let (sender, answer) = oneshot::channel();
        {
            // Checked under the lock `refuse_all` takes, so no prompt opens after it.
            let mut answers = self.answers.lock().unwrap();
            if self.outbox.closing() {
                return false;
            }
            let id = self.outbox.next_id();
            answers.insert(id, sender);
            self.outbox.emit("trust", json!({ "id": id, "origin": origin }));
        }
        answer.await.unwrap_or(false)
    }

    async fn set_trusted(&self, origin: &str, trusted: bool) -> Result<()> {
        self.store
            .change(|servers| {
                let mut next = servers.clone();
                next.retain(|server| trusted || server != origin);
                if trusted && !next.iter().any(|server| server == origin) {
                    next.push(origin.to_owned());
                }
                next
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_prompt_per_server_and_refused_when_quitting() {
        let dir = tempfile::tempdir().unwrap();
        let (events, received) = async_channel::unbounded();
        let outbox = Outbox::new(events);
        let path = dir.path().join("server-trust.json");
        let trust = Trust::new(path.clone(), outbox.clone());
        let origin = "https://outpost.example.com";
        let first = tokio::spawn({
            let trust = trust.clone();
            async move { trust.ensure(origin).await }
        });
        let second = tokio::spawn({
            let trust = trust.clone();
            async move { trust.ensure("https://outpost.example.com/").await }
        });
        let prompt = received.recv().await.unwrap().as_json().unwrap().clone();
        assert_eq!(prompt["event"], "trust");
        assert_eq!(prompt["origin"], origin);
        trust.answer(prompt["id"].as_u64().unwrap(), true);
        assert!(first.await.unwrap().unwrap());
        assert!(second.await.unwrap().unwrap());
        assert!(received.try_recv().is_err(), "both waited for the same prompt");
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "[\n  \"https://outpost.example.com\"\n]");

        let other = tokio::spawn({
            let trust = trust.clone();
            async move { trust.ensure("https://other.example.com").await }
        });
        received.recv().await.unwrap();
        trust.refuse_all();
        assert!(!other.await.unwrap().unwrap());
        trust.forget(origin).await.unwrap();
        let reloaded = Trust::new(path, outbox);
        reloaded.load().await.unwrap();
        assert!(!reloaded.has(origin));
    }
}

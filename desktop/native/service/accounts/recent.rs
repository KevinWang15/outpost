//! Recent sessions: the ten remote sessions panes connected to
//! last, kept in the profile. The home view gets their labels; the references that
//! open them stay in the service.
use super::{
    auth::{js_length, present, valid_id},
    json_store::JsonStore,
};
use crate::service::{
    ServiceError,
    error::Result,
    types::{RecentEntry, SessionRef, is_harness_id},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

const LIMIT: usize = 10;

pub struct Recent {
    store: JsonStore<Vec<RecentEntry>>,
}

/// An entry as the file may hold it, checked before it loads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    server: String,
    account_id: String,
    target_id: String,
    session_id: String,
    title: String,
    #[serde(default, deserialize_with = "present")]
    machine: Option<String>,
    tool: String,
    last_connected_at: f64,
    #[serde(default, deserialize_with = "present")]
    last_activity_at: Option<f64>,
}

impl Stored {
    fn entry(self) -> Option<RecentEntry> {
        let valid = [&self.account_id, &self.target_id, &self.session_id].iter().all(|id| valid_id(id))
            && js_length(&self.title) <= 512
            && self.machine.as_deref().is_none_or(|machine| js_length(machine) <= 256)
            && is_harness_id(&self.tool)
            && self.last_connected_at.is_finite()
            && self.last_connected_at >= 0.
            && self.last_activity_at.is_none_or(|at| at.is_finite() && at >= 0.);
        if !valid {
            return None;
        }
        let session = SessionRef {
            // A file names no server Outpost would not connect to.
            server: outpost_client::workspace::address(&self.server).ok()?,
            account_id: self.account_id,
            target_id: self.target_id,
            session_id: self.session_id,
        };
        Some(RecentEntry {
            id: session.key(),
            session,
            title: self.title,
            machine: self.machine.filter(|machine| !machine.is_empty()),
            tool: self.tool,
            last_connected_at: self.last_connected_at,
            last_activity_at: self.last_activity_at,
        })
    }
}

impl Recent {
    pub fn new(path: PathBuf) -> Self {
        Self { store: JsonStore::new(path, Vec::new()) }
    }

    pub async fn load(&self) -> Result<()> {
        self.store
            .load(Some("Could not read recent sessions."), |raw| {
                let Value::Array(items) = raw else {
                    return Err(ServiceError::new("Invalid recent sessions."));
                };
                let mut entries: Vec<RecentEntry> = Vec::new();
                for item in items.into_iter().filter(Value::is_object) {
                    let Some(entry) = Stored::deserialize(item).ok().and_then(Stored::entry) else { continue };
                    match entries.iter_mut().find(|known| known.id == entry.id) {
                        Some(known) if known.last_connected_at <= entry.last_connected_at => *known = entry,
                        Some(_) => {}
                        None => entries.push(entry),
                    }
                }
                entries.sort_by(|a, b| b.last_connected_at.total_cmp(&a.last_connected_at));
                entries.truncate(LIMIT);
                Ok(entries)
            })
            .await
    }

    /// The labels of the sessions `allowed` accepts, newest first.
    pub fn list(&self, allowed: impl Fn(&SessionRef) -> bool) -> Vec<Value> {
        self.store.read(|entries| {
            entries
                .iter()
                .filter(|entry| allowed(&entry.session))
                .map(|entry| {
                    let mut summary = json!({
                        "id": entry.id,
                        "server": entry.session.server,
                        "title": entry.title,
                        "tool": entry.tool,
                        "lastConnectedAt": entry.last_connected_at,
                    });
                    if let Some(machine) = entry.machine.as_deref().filter(|machine| !machine.is_empty()) {
                        summary["machine"] = json!(machine);
                    }
                    if let Some(at) = entry.last_activity_at {
                        summary["lastActivityAt"] = json!(at);
                    }
                    summary
                })
                .collect()
        })
    }

    pub fn get(&self, id: &str) -> Option<RecentEntry> {
        self.store.read(|entries| entries.iter().find(|entry| entry.id == id).cloned())
    }

    pub async fn remember(&self, mut entry: RecentEntry) -> Result<()> {
        self.store
            .change(|entries| {
                let id = entry.id.clone();
                if entry.last_activity_at.is_none()
                    && let Some(prev) = entries.iter().find(|known| known.id == id)
                {
                    entry.last_activity_at = prev.last_activity_at;
                }
                let others = entries.iter().filter(|known| known.id != id).cloned();
                std::iter::once(entry).chain(others).take(LIMIT).collect()
            })
            .await
    }

    pub async fn note_activity(&self, id: &str, at_ms: f64) -> Result<bool> {
        if !at_ms.is_finite() || at_ms <= 0. {
            return Ok(false);
        }
        let mut updated = false;
        self.store
            .change(|entries| {
                entries
                    .iter()
                    .map(|entry| {
                        if entry.id == id && entry.last_activity_at.is_none_or(|prev| at_ms > prev) {
                            updated = true;
                            RecentEntry { last_activity_at: Some(at_ms), ..entry.clone() }
                        } else {
                            entry.clone()
                        }
                    })
                    .collect()
            })
            .await?;
        Ok(updated)
    }

    pub async fn clear(&self) -> Result<()> {
        self.store.change(|_| Vec::new()).await
    }

    pub async fn retain(&self, allowed: impl Fn(&SessionRef) -> bool) -> Result<()> {
        self.store.change(|entries| entries.iter().filter(|entry| allowed(&entry.session)).cloned().collect()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(session: &str, at: f64) -> Value {
        json!({
            "server": "https://outpost.example.com/", "accountId": "a", "targetId": "m", "sessionId": session,
            "title": format!("Session {session}"), "machine": "Devbox", "tool": "codex", "lastConnectedAt": at,
        })
    }

    #[tokio::test]
    async fn the_file_loads_checked_newest_first_and_ten_at_most() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent-sessions.json");
        let mut items: Vec<Value> = (0..12).map(|n| stored(&format!("s{n}"), n as f64)).collect();
        items.push(stored("s0", 100.));
        let mut bad_tool = stored("x", 1.);
        bad_tool["tool"] = json!("vim");
        let mut null_machine = stored("y", 1.);
        null_machine["machine"] = Value::Null;
        let mut remote = stored("z", 1.);
        remote["server"] = json!("http://remote.example");
        items.extend([bad_tool, null_machine, remote, json!(["s"]), json!(null)]);
        std::fs::write(&path, Value::Array(items).to_string()).unwrap();
        let recent = Recent::new(path.clone());
        recent.load().await.unwrap();
        let list = recent.list(|_| true);
        assert_eq!(list.len(), 10);
        assert_eq!(list[0]["title"], "Session s0", "the newest connection of a session counts");
        assert_eq!(list[0]["server"], "https://outpost.example.com");
        assert_eq!(list[0]["machine"], "Devbox");
        assert_eq!(list[1]["title"], "Session s11");

        let entry = recent.get(list[3]["id"].as_str().unwrap()).unwrap();
        recent.remember(RecentEntry { last_connected_at: 200., last_activity_at: Some(150.), ..entry.clone() }).await.unwrap();
        assert_eq!(recent.list(|_| true)[0]["id"], entry.id);
        assert_eq!(recent.list(|_| true)[0]["lastActivityAt"], json!(150.));
        // Reopening preserves last_activity_at instead of resetting it to last_connected_at.
        recent.remember(RecentEntry { last_connected_at: 300., last_activity_at: None, ..entry.clone() }).await.unwrap();
        assert_eq!(recent.list(|_| true)[0]["lastActivityAt"], json!(150.));
        // Real activity advances last_activity_at monotonically.
        assert!(recent.note_activity(&entry.id, 250.).await.unwrap());
        assert!(!recent.note_activity(&entry.id, 180.).await.unwrap());
        assert_eq!(recent.list(|_| true)[0]["lastActivityAt"], json!(250.));
        recent.retain(|session| session.session_id != entry.session.session_id).await.unwrap();
        assert_eq!(recent.list(|_| true).len(), 9);
        recent.clear().await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "[]");

        std::fs::write(&path, "{}").unwrap();
        assert_eq!(Recent::new(path).load().await.unwrap_err().message, "Invalid recent sessions.");
    }
}

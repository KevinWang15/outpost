//! Saved app logins, one per trusted origin. Each change is written
//! before the app uses it; only trusted servers' logins load.
use super::{auth::server_origin, json_store::JsonStore};
use crate::service::{ServiceError, error::Result, types::SessionRef};
use outpost_client::{api::Credential, workspace::Workspace};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedLogin {
    pub origin: String,
    #[serde(flatten)]
    pub credential: Arc<Credential>,
}

impl SavedLogin {
    pub fn workspaces(&self) -> Vec<Workspace> {
        Workspace::all(&self.origin, self.credential.clone())
    }
}

pub struct LoginStore {
    store: JsonStore<Vec<SavedLogin>>,
}

impl LoginStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(path, Vec::new()),
        }
    }

    pub fn accounts(&self) -> Vec<SavedLogin> {
        self.store.read(Vec::clone)
    }

    pub fn account(&self, origin: &str) -> Option<SavedLogin> {
        self.store
            .read(|logins| logins.iter().find(|login| login.origin == origin).cloned())
    }

    pub fn list(&self) -> Vec<Workspace> {
        self.store
            .read(|logins| logins.iter().flat_map(SavedLogin::workspaces).collect())
    }

    pub fn get(&self, key: &str) -> Option<Workspace> {
        let origin = outpost_client::workspace::origin(key);
        Workspace::find(origin, &self.account(origin)?.credential, key)
    }

    pub fn owns(&self, session: &SessionRef) -> bool {
        self.store.read(|logins| {
            logins.iter().any(|login| {
                login.credential.account.id == session.account_id
                    && login.credential.owns_server(&login.origin, &session.server)
            })
        })
    }

    /// A directory response cannot restore a signed-out or replaced login.
    pub async fn refresh(&self, old: &SavedLogin, login: SavedLogin) -> Result<()> {
        self.store
            .change(|logins| {
                let mut next = logins.clone();
                if let Some(entry) = next.iter_mut().find(|l| *l == old) {
                    *entry = login;
                }
                next
            })
            .await
    }

    /// Read the logins of servers `allowed` accepts, skipping malformed entries.
    pub async fn load(&self, allowed: impl Fn(&str) -> bool) -> Result<()> {
        self.store
            .load(Some("Could not read app server logins."), |raw| {
                let Value::Array(items) = raw else {
                    return Err(ServiceError::new("Invalid app server login file."));
                };
                let mut logins = Vec::new();
                for item in items.into_iter().filter(Value::is_object) {
                    let Ok(login) = SavedLogin::deserialize(item) else {
                        continue;
                    };
                    let Ok(origin) = server_origin(&login.origin) else {
                        continue;
                    };
                    if login.credential.valid_at(0) && allowed(&origin) {
                        replace(&mut logins, SavedLogin { origin, ..login });
                    }
                }
                Ok(logins)
            })
            .await
    }

    pub async fn put(&self, login: SavedLogin) -> Result<()> {
        self.store
            .change(|logins| {
                let mut next = logins.clone();
                replace(&mut next, login);
                next
            })
            .await
    }

    /// Remove this login, unless another has replaced it.
    pub async fn remove(&self, login: &SavedLogin) -> Result<()> {
        self.store
            .change(|logins| {
                logins
                    .iter()
                    .filter(|saved| {
                        saved.credential.token != login.credential.token || saved.origin != login.origin
                    })
                    .cloned()
                    .collect()
            })
            .await
    }
}

/// Put the login in its server's place, or last for a new server.
fn replace(logins: &mut Vec<SavedLogin>, login: SavedLogin) {
    match logins.iter_mut().find(|saved| saved.origin == login.origin) {
        Some(saved) => *saved = login,
        None => logins.push(login),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn only_valid_logins_of_allowed_servers_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server-logins.json");
        let login = |origin: &str, token: &str| {
            let account = json!({ "id": "a", "name": "N", "email": null });
            json!({ "origin": origin, "token": token, "expiresAt": 1, "account": account })
        };
        let token = format!("op_app_{}", "a".repeat(43));
        let file = json!([
            login("https://a.example/", &token),
            login("https://b.example", &token),
            login("https://a.example", &format!("op_app_{}", "b".repeat(43))),
            login("http://remote.example", &token),
            login("https://c.example", "op_app_short"),
            {"origin": "https://d.example"},
            "text",
        ]);
        std::fs::write(&path, file.to_string()).unwrap();
        let store = LoginStore::new(path.clone());
        store.load(|origin| origin != "https://b.example").await.unwrap();
        let logins = store.list();
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0].origin, "https://a.example");
        assert!(
            logins[0].credential.token.ends_with('b'),
            "a later entry for a server replaces the earlier"
        );

        std::fs::write(&path, "{}").unwrap();
        assert_eq!(
            LoginStore::new(path.clone())
                .load(|_| true)
                .await
                .unwrap_err()
                .message,
            "Invalid app server login file."
        );
        std::fs::write(&path, "[").unwrap();
        assert_eq!(
            LoginStore::new(path).load(|_| true).await.unwrap_err().message,
            "Could not read app server logins."
        );
    }
}

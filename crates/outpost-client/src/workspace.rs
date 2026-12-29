//! One login belongs to one trusted origin. A direct login exposes that origin
//! as its workspace. A Gateway login exposes zero or more paired workspaces.
//! Only the public origin receives credentials. The stable workspace URL is
//! also a browser link and a namespace for recents, tabs and drafts.
use crate::{
    ServiceError,
    api::{self, Call, Credential},
    auth::{self, Login},
    error::Result,
    types::{DesktopLaunch, SessionRef},
};
use outpost_protocol::auth::{GatewayServer, REVISION_HEADER, SERVER_HEADER, VERSION_HEADER};
use reqwest::header::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directory {
    pub servers: Vec<GatewayServer>,
}

impl Directory {
    fn lookup(&self, origin: &str, address: &str) -> Option<&GatewayServer> {
        let (host, id) = address.split_once("/?server=")?;
        self.servers
            .iter()
            .find(|server| origin == host && server.id == id)
    }

    pub(crate) fn valid(&self) -> bool {
        let mut seen = std::collections::HashSet::new();
        self.servers.iter().all(|s| {
            auth::valid_uuid(&s.id)
                && auth::valid_uuid(&s.revision)
                && auth::text(&s.name, 512)
                && seen.insert(&s.id)
        })
    }
}

pub fn key(origin: &str, id: &str) -> String {
    format!("{origin}/?server={id}")
}

pub fn machine_link(address: &str, target: Option<&str>) -> String {
    let Ok(mut url) = url::Url::parse(address) else {
        return address.to_owned();
    };
    match target {
        Some(id) => url.query_pairs_mut().append_pair("target", id),
        None => url.query_pairs_mut().append_pair("add", "1"),
    };
    url.into()
}

pub fn templates_link(address: &str) -> String {
    let Ok(mut url) = url::Url::parse(address) else {
        return address.to_owned();
    };
    url.query_pairs_mut().append_pair("templates", "1");
    url.into()
}

pub fn origin(address: &str) -> &str {
    address
        .split_once("/?server=")
        .map_or(address, |(origin, _)| origin)
}

impl Credential {
    pub fn owns_server(&self, origin: &str, address: &str) -> bool {
        match &self.gateway {
            None => origin == address,
            Some(directory) => directory.lookup(origin, address).is_some(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GatewayRoute {
    pub origin: String,
    pub headers: HeaderMap,
}

/// Parse a saved workspace URL. Sign-in and trust still require a bare origin.
pub fn address(value: &str) -> Result<String> {
    if let Some((origin, id)) = value.split_once("/?server=")
        && auth::valid_uuid(id)
    {
        return Ok(key(&auth::server_origin(origin)?, id));
    }
    auth::server_origin(value)
}

#[derive(Clone, PartialEq, Eq)]
pub struct Workspace {
    pub key: String,
    pub origin: String,
    pub credential: Arc<Credential>,
    pub server: Option<GatewayServer>,
}

impl Workspace {
    fn new(origin: &str, credential: Arc<Credential>, server: Option<&GatewayServer>) -> Self {
        Self {
            key: server.map_or_else(|| origin.to_owned(), |s| key(origin, &s.id)),
            origin: origin.to_owned(),
            credential,
            server: server.cloned(),
        }
    }

    /// Keep an empty Gateway account visible for pairing and sign-out.
    pub fn all(origin: &str, credential: Arc<Credential>) -> Vec<Self> {
        if let Some(directory) = &credential.gateway
            && !directory.servers.is_empty()
        {
            return directory
                .servers
                .iter()
                .map(|s| Self::new(origin, credential.clone(), Some(s)))
                .collect();
        }
        vec![Self::new(origin, credential, None)]
    }

    pub fn find(origin: &str, credential: &Arc<Credential>, address: &str) -> Option<Self> {
        let server = match &credential.gateway {
            Some(directory) if !directory.servers.is_empty() => Some(directory.lookup(origin, address)?),
            _ if address == origin => None,
            _ => return None,
        };
        Some(Self::new(origin, credential.clone(), server))
    }

    /// Other pairings changing state do not invalidate this server's requests or activity stream.
    pub fn same_route(&self, other: &Self) -> bool {
        self.key == other.key && self.credential.token == other.credential.token && self.server == other.server
    }

    pub fn unavailable(&self) -> Option<&'static str> {
        match &self.server {
            None if self.credential.gateway.is_some() => Some("Pair a server in your browser, then refresh."),
            Some(server) if !server.acknowledged => Some("Review access in your browser, then refresh."),
            Some(server) if !server.online => Some("This server is offline."),
            _ => None,
        }
    }

    pub fn owns(&self, session: &SessionRef) -> bool {
        self.key == session.server
            && self.credential.account.id == session.account_id
            && self.credential.owns_server(&self.origin, &self.key)
    }

    pub(crate) fn headers(&self) -> Result<HeaderMap> {
        let mut headers = api::bearer(&self.credential.token)?;
        if let Some(server) = &self.server {
            let field = |value: &str| {
                HeaderValue::from_str(value).map_err(|_| ServiceError::new("Invalid Gateway selection."))
            };
            headers.insert(SERVER_HEADER, field(&server.id)?);
            headers.insert(REVISION_HEADER, field(&server.revision)?);
            headers.insert(
                VERSION_HEADER,
                HeaderValue::from_static(outpost_protocol::WORKSPACE_VERSION),
            );
        }
        Ok(headers)
    }

    pub async fn request(&self, client: &reqwest::Client, call: &Call) -> Result<Option<Value>> {
        if let Some(reason) = self.unavailable() {
            return Err(ServiceError::new(reason));
        }
        api::send_with(client, &self.origin, self.headers()?, call).await
    }

    pub fn launch(&self, session: &SessionRef, answer: Option<Value>) -> Result<DesktopLaunch> {
        let mut launch = auth::parse_launch(answer)?;
        if !self.owns(session)
            || launch.session.server != self.origin
            || launch.session.account_id != session.account_id
            || launch.session.target_id != session.target_id
            || launch.session.session_id != session.session_id
        {
            return Err(ServiceError::new(
                "The server returned a different session. Connect again.",
            ));
        }
        launch.session.server = self.key.clone();
        if self.server.is_some() {
            launch.gateway = Some(GatewayRoute {
                origin: self.origin.clone(),
                headers: self.headers()?,
            });
        }
        Ok(launch)
    }
}

/// Refresh the directory once per login. Losing the Gateway marker must
/// never turn an existing routed login into a direct workspace.
pub async fn check(client: &reqwest::Client, origin: &str, current: &Credential) -> Result<Option<Directory>> {
    let response = api::send(client, origin, Some(&current.token), &Call::get("/account")).await?;
    let login: Login = auth::parse(response, "Invalid server account response.")?;
    if !login.valid()
        || login.account.id != current.account.id
        || current.gateway.is_some() != login.gateway.is_some()
    {
        return Err(ServiceError::new("Invalid server account response."));
    }
    Ok(login.gateway)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_gateway_and_policy_changes_preserve_login_scope_and_stable_links() {
        let root = "https://gw.example";
        let mut login: Credential = serde_json::from_value(json!({
            "account": {"id": "me", "name": "Test", "email": null},
            "expiresAt": 4102444800000_i64,
            "token": format!("op_app_{}", auth::random_proof())
        }))
        .unwrap();
        let direct = Workspace::all(root, Arc::new(login.clone())).remove(0);
        assert_eq!(direct.key, root);
        assert_eq!(direct.headers().unwrap().len(), 1);
        login.gateway = Some(Directory { servers: vec![] });
        let empty = Workspace::all(root, Arc::new(login.clone())).remove(0);
        assert!(empty.unavailable().is_some());
        assert!(!login.owns_server(root, root));

        let mut server = GatewayServer {
            id: auth::random_uuid(),
            name: "Studio".into(),
            revision: auth::random_uuid(),
            online: true,
            acknowledged: true,
        };
        let url = key(root, &server.id);
        assert_eq!(address(&url).unwrap(), url);
        assert!(auth::server_origin(&url).is_err());
        assert_eq!(
            machine_link(&url, Some("machine")),
            format!("{url}&target=machine")
        );
        assert!(address(&format!("{url}&server=another")).is_err());
        assert!(Workspace::find(root, &empty.credential, &url).is_none());
        let current = |server: &GatewayServer| {
            let mut updated = login.clone();
            updated.gateway = Some(Directory {
                servers: vec![server.clone()],
            });
            Workspace::find(root, &Arc::new(updated), &url).unwrap()
        };
        let original = current(&server);
        assert_eq!(original.headers().unwrap()[REVISION_HEADER], server.revision);
        server.revision = auth::random_uuid();
        server.acknowledged = false;
        let pending = current(&server);
        assert!(pending.unavailable().is_some());
        assert!(!pending.same_route(&original));
        server.acknowledged = true;
        let renewed = current(&server);
        assert_eq!(original.key, renewed.key);
        assert!(!renewed.same_route(&original));
        assert!(renewed.unavailable().is_none());
        assert_eq!(renewed.headers().unwrap()[REVISION_HEADER], server.revision);
    }
}

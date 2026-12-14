//! Account authentication and first-party Outpost Desktop PKCE / deep-link contracts.

use crate::harness::HarnessId;
use crate::target::DeploymentMode;
use crate::validate::{is_base64url_43, server_origin};
use serde::{Deserialize, Serialize};
use url::Url;

pub const DESKTOP_LOGIN_LIFETIME_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub const DESKTOP_AUTHORIZATION_LIFETIME_MS: u64 = 10 * 60 * 1000;

/// Selection metadata is public. It never grants access without a login.
pub const VERSION_HEADER: &str = "x-outpost-version";
pub const SERVER_HEADER: &str = "x-outpost-server";
pub const REVISION_HEADER: &str = "x-outpost-revision";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayServer {
    pub id: String,
    pub name: String,
    pub revision: String,
    pub acknowledged: bool,
    pub online: bool,
}

pub fn is_valid_desktop_proof(value: &str) -> bool {
    is_base64url_43(value)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct AccountUser {
    pub id: String,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct AuthState {
    pub mode: DeploymentMode,
    pub user: Option<AccountUser>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct AuthMessage {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct AccountSshKey {
    pub public_key: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DesktopAccount {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DesktopLogin {
    pub account: DesktopAccount,
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DesktopCredential {
    pub account: DesktopAccount,
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub expires_at: u64,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DesktopAuthorization {
    pub request_id: String,
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DesktopTarget {
    pub id: String,
    pub name: String,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DesktopSession {
    pub session_id: String,
    pub target_id: String,
    pub title: String,
    pub detail: String,
    pub tool: HarnessId,
    pub activity: crate::activity::SessionActivity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub last_used_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub last_activity_at: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub pending_prompts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DesktopLaunch {
    pub server: String,
    pub account_id: String,
    pub target_id: String,
    pub session_id: String,
    pub login_id: String,
    pub token: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub pending_prompts: u32,
}

pub fn desktop_login_callback(state: &str, code: &str) -> String {
    format!("outpost://login/{state}/{code}")
}

pub fn desktop_entry_url(
    server: &str,
    account_id: Option<&str>,
    session: Option<(&str, &str)>,
) -> Result<String, &'static str> {
    let origin = server_origin(server)?;
    let mut url = Url::parse("outpost://server").expect("valid constant URL");
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("origin", &origin);
        if let Some(acc) = account_id {
            pairs.append_pair("account", acc);
            if let Some((target_id, session_id)) = session {
                pairs.append_pair("target", target_id);
                pairs.append_pair("session", session_id);
            }
        }
    }
    Ok(url.into())
}

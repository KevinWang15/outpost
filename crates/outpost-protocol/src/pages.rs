//! Browser SPA entry routes loaded from `shared-data/pages.json`.

use serde::Deserialize;
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PagePaths {
    pub workspace: String,
    pub gateway_connect: String,
    pub chat: String,
    pub logs: String,
    pub onboarding: String,
    pub guide: String,
    pub terminal: String,
    pub desktop: String,
    pub desktop_authorize: String,
    pub login: String,
    pub signup: String,
    pub verify_email: String,
    pub forgot_password: String,
    pub reset_password: String,
}

pub fn page_paths() -> &'static PagePaths {
    static PATHS: OnceLock<PagePaths> = OnceLock::new();
    PATHS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared-data/pages.json"))
            .expect("shared-data/pages.json must be valid JSON")
    })
}

fn exact_paths() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        let p = page_paths();
        HashSet::from([
            p.workspace.as_str(),
            p.gateway_connect.as_str(),
            p.chat.as_str(),
            p.logs.as_str(),
            p.onboarding.as_str(),
            p.guide.as_str(),
            p.terminal.as_str(),
            p.desktop.as_str(),
            p.desktop_authorize.as_str(),
            p.login.as_str(),
            p.signup.as_str(),
            p.verify_email.as_str(),
            p.forgot_password.as_str(),
            p.reset_password.as_str(),
        ])
    })
}

/// Whether `pathname` is a registered SPA entry point (exact page path or `/guide/<slug>`).
pub fn is_spa_page_path(pathname: &str) -> bool {
    if exact_paths().contains(pathname) {
        return true;
    }
    if let Some(rest) = pathname.strip_prefix("/guide/") {
        let trimmed = rest.trim_end_matches('/');
        return !trimmed.is_empty()
            && trimmed.split('/').all(|seg| {
                !seg.is_empty()
                    && seg
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            });
    }
    false
}

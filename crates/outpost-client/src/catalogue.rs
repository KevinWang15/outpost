//! Validate a server's machines and sessions before displaying or opening them.
use crate::{
    ServiceError,
    auth::{ListedSession, SessionChoice, text, valid_id},
    error::Result,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;

/// A machine on an account (`DesktopTarget`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub id: String,
    pub name: String,
}

/// A server's machine list, as discovery and session creation both read it.
pub fn parse_targets(value: Option<Value>) -> Result<Vec<Target>> {
    let invalid = || ServiceError::new("Invalid server machine list.");
    let Some(Value::Array(items)) = value else {
        return Err(invalid());
    };
    if items.len() > 1000 {
        return Err(invalid());
    }
    items
        .into_iter()
        .map(|item| match serde_json::from_value::<Target>(item) {
            Ok(target) if valid_id(&target.id) && text(&target.name, 512) => Ok(target),
            _ => Err(invalid()),
        })
        .collect()
}

/// A machine's session list, every entry on that machine.
pub fn parse_sessions(value: Option<Value>, target_id: &str) -> Result<Vec<ListedSession>> {
    let invalid = || ServiceError::new("Invalid server session list.");
    let Some(Value::Array(items)) = value else {
        return Err(invalid());
    };
    if items.len() > 10_000 {
        return Err(invalid());
    }
    items
        .into_iter()
        .map(|item| match serde_json::from_value::<ListedSession>(item) {
            Ok(session) if session.valid(target_id) => Ok(session),
            _ => Err(invalid()),
        })
        .collect()
}

/// Titles in a person's order: case aside, then lowercase first, as `localeCompare`
/// orders plain names.
pub fn by_title(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a))
}

/// Most recently used first, then by title.
pub fn newest_first(a: &SessionChoice, b: &SessionChoice) -> Ordering {
    let used = |choice: &SessionChoice| choice.last_used_at.unwrap_or(0.);
    used(b).total_cmp(&used(a)).then_with(|| by_title(&a.title, &b.title))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn machine_lists_are_checked() {
        let targets = parse_targets(Some(json!([{"id":"m1","name":"Devbox","extra":1}]))).unwrap();
        assert_eq!(targets, [Target { id: "m1".into(), name: "Devbox".into() }]);
        for bad in [
            json!({}),
            json!([{"id":"bad id","name":"x"}]),
            json!([{"id":"m","name":""}]),
            json!([{"id":"m"}]),
        ] {
            assert_eq!(parse_targets(Some(bad)).unwrap_err().message, "Invalid server machine list.");
        }
        let sessions =
            json!([{"sessionId":"s","targetId":"m","title":"T","detail":"","tool":"codex","lastUsedAt":5}]);
        assert_eq!(parse_sessions(Some(sessions.clone()), "m").unwrap().len(), 1);
        assert!(parse_sessions(Some(sessions), "other").is_err());
        let null_time = json!([{"sessionId":"s","targetId":"m","title":"T","detail":"","tool":"codex","lastUsedAt":null}]);
        assert!(parse_sessions(Some(null_time), "m").is_err());
    }

    #[test]
    fn titles_order_as_people_read_them() {
        let mut titles = vec!["beta", "Alpha", "alpha", "Gamma"];
        titles.sort_by(|a, b| by_title(a, b));
        assert_eq!(titles, ["alpha", "Alpha", "beta", "Gamma"]);
    }
}

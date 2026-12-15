//! The same offline account and activity states drive renderer tests and browser development.
use crate::account::Catalogue;
use outpost_client::{activity::Status, auth::ListedSession};
use outpost_protocol::activity::{ActivityState::*, BlockedKind::*};

use serde_json::{Value, json};

pub const ORIGIN: &str = "https://terminal.example";

pub fn sessions() -> Catalogue {
    let mut catalogue = Catalogue::default();
    for (i, name) in ["Studio", "MacBook Pro", "Linux"].into_iter().enumerate() {
        catalogue.targets.push(outpost_client::catalogue::Target {
            id: format!("box-{i}"),
            name: name.into(),
        });
    }
    let rows = [
        ("Release checks", "codex", "Studio", Working, None, Some(68)),
        (
            "Refactor API client",
            "claude",
            "Studio",
            Waiting,
            Some(Permission),
            None,
        ),
        (
            "iOS keyboard",
            "codex",
            "MacBook Pro",
            Waiting,
            Some(Question),
            None,
        ),
        ("Search indexing", "claude", "Linux", Finished, None, None),
        ("Build pipeline", "codex", "Linux", Error, None, None),
        ("Update docs", "codex", "Studio", Idle, None, None),
    ];
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64;
    for (i, (title, tool, machine, state, blocked_kind, progress)) in rows.into_iter().enumerate() {
        let choice = ListedSession {
            session_id: format!("session-{i}"),
            target_id: catalogue
                .targets
                .iter()
                .find(|t| t.name == machine)
                .unwrap()
                .id
                .clone(),
            title: format!("{title} · {machine}"),
            tool: tool.into(),
            detail: String::new(),
            last_used_at: Some(now - [0., 60., 180., 720., 1860., 7200.][i] * 1000.),
            last_activity_at: None,
            pending_prompts: if i == 0 { 2 } else { 0 },
            activity: None,
        }
        .choice(ORIGIN, "demo", machine);
        catalogue.activity.insert(
            choice.id.clone(),
            Status {
                state,
                blocked_kind,
                progress,
            },
        );
        catalogue.sessions.push(choice);
    }
    catalogue
}

pub fn notes() -> outpost_protocol::session::SessionTodo {
    outpost_protocol::session::SessionTodo {
        scratchpad: "Release notes\nCheck the mobile builds before tagging.".into(),
        prompts: [
            "Run the integration tests on both platforms.",
            "Summarize the changes in Chinese.",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, text)| outpost_protocol::session::SessionTodoPrompt {
            id: format!("p{i}"),
            text: text.into(),
        })
        .collect(),
        updated_at: None,
    }
}

pub fn files() -> Vec<Value> {
    [
        (
            "build-report.md",
            "application/octet-stream",
            "published",
            3240,
        ),
        ("terminal.png", "image/png", "published", 321745),
        (
            "release.zip",
            "application/octet-stream",
            "received",
            12300415,
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, mime, source, size))| {
        json!({
            "name": name, "mediaType": mime, "source": source, "size": size,
            "id": format!("{i:032x}"), "createdAt": "2026-12-13T00:00:00Z"
        })
    })
    .collect()
}

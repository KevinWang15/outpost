use crate::{
    alerts::{AlertManager, AlertPayload, AlertTarget, StrongAlertPayload},
    bridge::Bridge,
    prefs::Preferences,
    service::ServiceEvent,
    workspace::Workspace,
};
use gpui::{components::ActivityState, *};
use outpost_protocol::activity::UrgentAlertStyle;
use serde_json::{Value, json};

/// All windows share the same login store, connection registry and link handler.
pub struct Hub {
    pub bridge: Option<Bridge>,
    pub prefs: Option<Preferences>,
    pub accounts: Value,
    pub error: String,
}
impl Global for Hub {}
impl Hub {
    pub fn start(links: async_channel::Receiver<String>, local_server_starting: bool, cx: &mut App) {
        let mut error = String::new();
        let bridge = match Bridge::start(local_server_starting) {
            Ok((bridge, events, mut service)) => {
                cx.on_app_quit(move |_| {
                    // Keep the profile lock until the service finishes its disk writes.
                    if let Err(error) = service.shutdown() {
                        eprintln!("{error}");
                    }
                    std::future::ready(())
                })
                .detach();
                cx.spawn(async move |cx| {
                    while let Ok(event) = events.recv().await {
                        cx.update(|cx| Self::dispatch(event, cx));
                    }
                })
                .detach();
                Some(bridge)
            }
            Err(e) => {
                error = e.to_string();
                None
            }
        };
        let b = bridge.clone();
        cx.spawn(async move |cx| {
            while let Ok(url) = links.recv().await {
                if !url.is_empty()
                    && let Some(b) = &b
                {
                    b.call(json!({"op":"link","value":url}))
                }
                cx.update(|cx| {
                    cx.activate(true);
                    if let Some(w) = cx.active_window().or_else(|| cx.windows().first().copied()) {
                        let _ = w.update(cx, |_, w, _| w.activate_window());
                    }
                })
            }
        })
        .detach();
        cx.set_global(Self {
            bridge,
            prefs: None,
            accounts: Value::Null,
            error,
        });
    }
    fn dispatch(event: ServiceEvent, cx: &mut App) {
        let windows: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|h| h.downcast::<Workspace>())
            .collect();
        if let ServiceEvent::Json(ref e) = event {
            let kind = e["event"].as_str().unwrap_or("");
            if kind == "prefs" || kind == "accounts" {
                let hub = cx.global_mut::<Self>();
                if kind == "prefs" {
                    hub.prefs = Some(Preferences::from_event(e));
                } else {
                    hub.accounts = e.clone();
                }
                for w in windows {
                    let _ = w.update(cx, |s, w, cx| s.service_event(event.clone(), w, cx));
                }
                return;
            }
            if kind == "sessionActivity" {
                Self::handle_session_activity(e, &windows, cx);
                return;
            }
            if kind == "urgentAlert" {
                Self::handle_urgent_alert(e, cx);
                return;
            }
        }
        let owner = event.pane_id().and_then(|n| {
            windows
                .iter()
                .find(|h| h.read(cx).is_ok_and(|s| s.remote.contains_key(&n)))
                .copied()
        });
        let request = event
            .as_json()
            .and_then(|e| e["window"].as_u64())
            .and_then(|id| {
                windows
                    .iter()
                    .find(|h| h.read(cx).is_ok_and(|s| s.id == id))
                    .copied()
            });
        let window = owner
            .or(request)
            .or_else(|| cx.active_window()?.downcast::<Workspace>())
            .or_else(|| windows.first().copied());
        if let Some(w) = window {
            let _ = w.update(cx, |s, w, cx| s.service_event(event, w, cx));
        }
    }

    fn handle_session_activity(e: &Value, windows: &[WindowHandle<Workspace>], cx: &mut App) {
        let Some(key) = e["key"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let state = e["state"].as_str().unwrap_or("");
        // If this session is already open in a Desktop pane, let that pane's own live
        // activity stream own its alert (it has richer blockedKind/completionId and focus state).
        let is_open = windows.iter().any(|h| {
            h.read(cx)
                .is_ok_and(|ws| ws.pane_id_for_session_key(key, cx).is_some())
        });
        if is_open {
            return;
        }
        if !matches!(state, "waiting" | "finished" | "error") {
            AlertManager::clear_key(key, cx);
            return;
        }
        if e["alert"] != true {
            return;
        }
        let prefs = cx
            .try_global::<Self>()
            .and_then(|h| h.prefs.clone())
            .unwrap_or_default();
        let name = e["sessionName"].as_str().unwrap_or("Agent");
        let target_name = e["targetName"].as_str().unwrap_or("");
        let detail = e["detail"].as_str().filter(|s| !s.is_empty());
        let (title, activity_state, base_sub) = match state {
            "error" => (
                format!("{name} hit an error"),
                ActivityState::Error,
                "Error",
            ),
            "waiting" => (
                format!("{name} needs you"),
                ActivityState::Attention,
                e["label"].as_str().unwrap_or("Waiting for you"),
            ),
            _ => (
                format!("{name} needs you"),
                ActivityState::Attention,
                "Finished turn",
            ),
        };
        let mut parts: Vec<&str> = Vec::new();
        if !target_name.is_empty() {
            parts.push(target_name);
        }
        parts.push(base_sub);
        if let Some(detail) = detail {
            parts.push(detail);
        }
        let subtitle = parts.join(" · ");
        let signature = format!("sse:{state}:{}", e["occurrenceId"].as_str().or(detail).unwrap_or(""));
        let origin = e["server"].as_str().unwrap_or("").to_owned();
        let target_id = e["targetId"].as_str().unwrap_or("").to_owned();
        let session_id = e["sessionId"].as_str().unwrap_or("").to_owned();
        if origin.is_empty() || target_id.is_empty() || session_id.is_empty() {
            return;
        }
        AlertManager::notify(
            AlertPayload {
                key: key.to_owned(),
                title,
                subtitle,
                state: activity_state,
                target: AlertTarget::Session {
                    session_key: key.to_owned(),
                    origin,
                    target_id,
                    session_id,
                    name: name.to_owned(),
                },
                signature,
            },
            &prefs,
            cx,
        );
    }

    fn handle_urgent_alert(e: &Value, cx: &mut App) {
        let Some(alert_id) = e["alertId"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let Some(key) = e["key"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let Some(title) = e["title"].as_str().filter(|s| !s.trim().is_empty()) else {
            return;
        };
        let Some(message) = e["message"].as_str().filter(|s| !s.trim().is_empty()) else {
            return;
        };
        let style = e["style"]
            .as_str()
            .and_then(UrgentAlertStyle::parse)
            .unwrap_or(UrgentAlertStyle::Spotlight);
        let origin = e["server"].as_str().unwrap_or("").to_owned();
        let target_id = e["targetId"].as_str().unwrap_or("").to_owned();
        let session_id = e["sessionId"].as_str().unwrap_or("").to_owned();
        if origin.is_empty() || target_id.is_empty() || session_id.is_empty() {
            return;
        }
        let target_name = e["targetName"].as_str().unwrap_or("");
        let session_name = e["sessionName"].as_str().unwrap_or("Agent");
        let metadata = if target_name.is_empty() {
            Some(session_name.to_owned())
        } else {
            Some(format!("{target_name} · {session_name}"))
        };
        let badge = e["badge"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let url = e["url"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let action_label = e["actionLabel"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let prefs = cx
            .try_global::<Self>()
            .and_then(|h| h.prefs.clone())
            .unwrap_or_default();
        AlertManager::notify_strong(
            StrongAlertPayload {
                id: alert_id.to_owned(),
                style,
                badge,
                title: title.to_owned(),
                message: message.to_owned(),
                metadata,
                url,
                action_label,
                target: AlertTarget::Session {
                    session_key: key.to_owned(),
                    origin,
                    target_id,
                    session_id,
                    name: session_name.to_owned(),
                },
            },
            &prefs,
            cx,
        );
    }
}

use super::*;
use gpui::icons::{Icon, IconSize};
use outpost_protocol::{
    harness::DriverKind,
    session::{DeliveryMode, McpServer, Session, SessionStatus, format_context_window},
};
use serde::Deserialize;

pub(super) const INFO_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘I"
} else {
    "Ctrl+Shift+I"
};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProviderInfo {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) api: String,
    pub(super) base_url: String,
    pub(super) model: Option<String>,
    pub(super) summary: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProxyInfo {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) host: String,
    pub(super) port: i64,
    pub(super) tls: bool,
    pub(super) summary: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionInfoPayload {
    pub(super) origin: String,
    pub(super) server_name: String,
    #[serde(default)]
    pub(super) is_local_server: bool,
    #[serde(default)]
    pub(super) account_name: String,
    #[serde(default)]
    pub(super) account_email: Option<String>,
    pub(super) target_id: String,
    #[serde(default)]
    pub(super) machine: String,
    pub(super) session: Session,
    #[serde(default)]
    pub(super) start_command: String,
    #[serde(default)]
    pub(super) start_command_note: String,
    #[serde(default)]
    pub(super) provider: Option<ProviderInfo>,
    #[serde(default)]
    pub(super) proxy: Option<ProxyInfo>,
}

pub(super) struct SessionInfoState {
    pub(super) open: bool,
    pub(super) pane: Option<Id>,
    pub(super) title: String,
    pub(super) loading: bool,
    pub(super) data: Option<SessionInfoPayload>,
    pub(super) error: String,
    pub(super) load_seq: u64,
    pub(super) reveal_secrets: bool,
    scroll: ScrollHandle,
    pub(super) focus: FocusHandle,
}

impl SessionInfoState {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            open: false,
            pane: None,
            title: String::new(),
            loading: false,
            data: None,
            error: String::new(),
            load_seq: 0,
            reveal_secrets: false,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.pane = None;
        self.reveal_secrets = false;
    }
}

/// Whether an environment variable name looks like it holds a secret/credential.
pub(super) fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "AUTH",
        "COOKIE",
        "CREDENTIAL",
        "PRIVATE",
        "JWT",
        "BEARER",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

fn format_timestamp_parts<Tz: chrono::TimeZone>(
    timestamp: &str,
    now: chrono::DateTime<chrono::Utc>,
    tz: &Tz,
) -> (String, Option<String>)
where
    Tz::Offset: std::fmt::Display,
{
    let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) else {
        let fallback = timestamp.get(..16).unwrap_or(timestamp).replace('T', " ");
        return (fallback, None);
    };
    let utc = parsed.with_timezone(&chrono::Utc);
    let abs = parsed.with_timezone(tz).format("%Y-%m-%d %H:%M").to_string();
    let secs = (now - utc).num_seconds();
    let rel = if secs < 0 {
        None
    } else if secs < 45 {
        Some("just now".to_owned())
    } else if secs < 3600 {
        Some(format!("{}m ago", (secs + 30) / 60))
    } else if secs < 86_400 {
        Some(format!("{}h ago", secs / 3600))
    } else if secs < 86_400 * 30 {
        Some(format!("{}d ago", secs / 86_400))
    } else {
        Some(format!("{}mo ago", secs / (86_400 * 30)))
    };
    (abs, rel)
}

fn session_status_label(session: &Session) -> (&'static str, u32) {
    match session.driver {
        Some(DriverKind::Terminal) => match session.status {
            SessionStatus::Attached => ("Running in Terminal (attached)", 0x4ade80),
            SessionStatus::Detached => ("Running in Terminal (detached)", 0x93c5fd),
            SessionStatus::Ready => ("Running in Terminal (ready)", 0x4ade80),
            SessionStatus::Stopped => ("Stopped", MUTED),
        },
        Some(DriverKind::Chat) => match session.status {
            SessionStatus::Attached => ("Running in Chat (attached)", 0x4ade80),
            SessionStatus::Detached => ("Running in Chat (detached)", 0x93c5fd),
            SessionStatus::Ready => ("Running in Chat (ready)", 0x4ade80),
            SessionStatus::Stopped => ("Stopped", MUTED),
        },
        None => ("Stopped", MUTED),
    }
}

fn pill(label: impl Into<SharedString>, fg: u32, bg: u32, border: u32) -> Div {
    div()
        .flex_none()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(999.))
        .bg(rgb(bg))
        .border_1()
        .border_color(rgb(border))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(fg))
        .child(label.into())
}

fn section_heading(glyph: LucideIcon, title: &'static str, badge: Option<String>) -> Div {
    row()
        .gap(px(6.))
        .px(px(2.))
        .child(lucide_icon(glyph).size(px(13.)).text_color(rgb(MUTED)))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xa8a8a8))
                .child(title),
        )
        .when_some(badge, |el, count| {
            el.child(pill(count, MUTED, 0x1d1d1d, 0x2c2c2c))
        })
}

fn info_card() -> Div {
    col()
        .w_full()
        .rounded(px(9.))
        .bg(rgb(0x181818))
        .border_1()
        .border_color(rgb(0x262626))
        .overflow_hidden()
}

fn info_divider() -> Div {
    div().w_full().h(px(1.)).bg(rgb(0x222222))
}

fn copy_icon_button(
    id: impl Into<ElementId>,
    hint: &'static str,
    toast_label: String,
    value: String,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(gpui::accesskit::Role::Button)
        .focusable()
        .tab_stop(true)
        .size(px(24.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .text_color(rgb(MUTED))
        .cursor_pointer()
        .hover(|s| s.bg(rgba(0xffffff16)).text_color(rgb(TEXT)))
        .tooltip(move |w, cx| Tooltip::text(hint, w, cx))
        .on_click(cx.listener(move |s, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
            s.show_toast(None, format!("Copied {toast_label}"), false, cx);
        }))
        .child(lucide_icon(LucideIcon::Copy).size(px(12.5)))
}

fn kv_row(
    label: &'static str,
    value: AnyElement,
    trailing: Option<AnyElement>,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_start()
        .w_full()
        .px(px(13.))
        .py(px(9.))
        .gap(px(12.))
        .child(
            div()
                .w(px(120.))
                .flex_none()
                .pt(px(1.))
                .text_size(px(12.))
                .text_color(rgb(MUTED))
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(value))
        .children(trailing)
}

fn mono_value(value: impl Into<SharedString>, color: u32) -> Div {
    div()
        .min_w_0()
        .font_family(crate::terminal::FAMILY)
        .text_size(px(12.))
        .text_color(rgb(color))
        .child(value.into())
}

impl Workspace {
    pub(super) fn session_info_menu_entry(&self, id: Id, cx: &Context<Self>) -> MenuEntry {
        let entry = MenuEntry::item_with_icon(
            "Session info…",
            LucideIcon::Info,
            cx.listener(move |s, _, w, cx| s.open_session_info(id, w, cx)),
        );
        if self.tabs.get(self.current).map(|tab| tab.active) == Some(id) {
            entry.with_shortcut(INFO_SHORTCUT)
        } else {
            entry
        }
    }

    pub(super) fn open_session_info(
        &mut self,
        id: Id,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_managed(id, cx) {
            return;
        }
        if self.todo.open {
            self.flush_session_todo(cx);
            self.todo.close();
        }
        if self.deliveries.open {
            self.deliveries.reset();
        }
        self.select(id, w, cx);
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        let switching = self.info.pane != Some(id);
        let raw_title = pane.read(cx).title.clone();
        let short_title = picker::split_session_title(&raw_title).0.to_owned();
        self.overlay = None;
        self.info.open = true;
        self.info.pane = Some(id);
        self.info.title = if short_title.is_empty() {
            raw_title
        } else {
            short_title
        };
        if switching {
            self.info.data = None;
            self.info.reveal_secrets = false;
        }
        self.info.loading = true;
        self.info.error.clear();
        self.info.load_seq += 1;
        let seq = self.info.load_seq;
        pane.read(cx).command("sessionInfo", json!({ "seq": seq }));
        self.info.focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn refresh_session_info(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.info.pane else {
            return;
        };
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        self.info.loading = true;
        self.info.error.clear();
        self.info.load_seq += 1;
        let seq = self.info.load_seq;
        pane.read(cx).command("sessionInfo", json!({ "seq": seq }));
        cx.notify();
    }

    pub(super) fn close_session_info(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.info.open {
            return;
        }
        self.info.close();
        self.restore_focus(w, cx);
        cx.notify();
    }

    pub(super) fn toggle_session_info(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.info.open {
            self.close_session_info(w, cx);
            return;
        }
        let Some(id) = self.tabs.get(self.current).map(|t| t.active) else {
            return;
        };
        if self.is_managed(id, cx) {
            self.open_session_info(id, w, cx);
        } else {
            self.show_toast(
                Some(id),
                "Session info is only available for managed Outpost sessions.".into(),
                false,
                cx,
            );
        }
    }

    pub(super) fn handle_session_info(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        if !self.info.open || self.info.pane != Some(id) {
            return;
        }
        let seq = e["seq"].as_u64().unwrap_or(0);
        if seq != self.info.load_seq {
            return;
        }
        match serde_json::from_value::<SessionInfoPayload>(e.clone()) {
            Ok(payload) => {
                self.info.title = payload.session.name.clone();
                self.info.loading = false;
                self.info.error.clear();
                self.info.data = Some(payload);
            }
            Err(err) => {
                self.info.loading = false;
                self.info.error = format!("Could not read session info: {err}");
            }
        }
        cx.notify();
    }

    pub(super) fn handle_session_info_error(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        if !self.info.open || self.info.pane != Some(id) {
            return;
        }
        let seq = e["seq"].as_u64().unwrap_or(0);
        if seq != self.info.load_seq {
            return;
        }
        self.info.loading = false;
        self.info.error = strval(e, "message");
        if self.info.error.is_empty() {
            self.info.error = "Could not load session info.".into();
        }
        cx.notify();
    }

    fn copy_session_info_json(&mut self, cx: &mut Context<Self>) {
        let Some(data) = &self.info.data else {
            return;
        };
        let mut session_value = serde_json::to_value(&data.session).unwrap_or(Value::Null);
        if !self.info.reveal_secrets
            && let Some(env_obj) = session_value
                .get_mut("config")
                .and_then(|c| c.get_mut("env"))
                .and_then(Value::as_object_mut)
        {
            for (k, v) in env_obj.iter_mut() {
                if is_sensitive_env_key(k) {
                    *v = json!("<masked>");
                }
            }
        }
        let summary = json!({
            "server": {
                "name": data.server_name,
                "origin": data.origin,
                "local": data.is_local_server,
            },
            "machine": {
                "id": data.target_id,
                "name": data.machine,
            },
            "provider": data.provider.as_ref().map(|p| json!({
                "id": p.id,
                "name": p.name,
                "api": p.api,
                "baseUrl": p.base_url,
                "model": p.model,
            })),
            "proxy": data.proxy.as_ref().map(|p| json!({
                "id": p.id,
                "name": p.name,
                "type": p.kind,
                "host": p.host,
                "port": p.port,
                "tls": p.tls,
            })),
            "startCommand": data.start_command,
            "session": session_value,
        });
        if let Ok(pretty) = serde_json::to_string_pretty(&summary) {
            cx.write_to_clipboard(ClipboardItem::new_string(pretty));
            self.show_toast(None, "Copied session info JSON".into(), false, cx);
        }
    }

    fn restart_from_session_info(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.info.pane else {
            return;
        };
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        let (name, working) = {
            let p = pane.read(cx);
            let name = self
                .info
                .data
                .as_ref()
                .map(|d| d.session.name.clone())
                .unwrap_or_else(|| self.info.title.clone());
            let working = matches!(p.activity.as_str(), "working" | "waiting");
            (name, working)
        };
        let detail = if working {
            "This ends the running coding tool and restarts it with the latest saved settings. It is working right now; restarting will interrupt the current turn."
        } else {
            "This ends the running coding tool and restarts it with the latest saved settings."
        };
        confirm(
            &format!("Restart {name}?"),
            detail,
            ["Cancel", "Restart now"],
            w,
            cx,
            move |s, w, cx| {
                if let Some(p) = s.panes.get(&id) {
                    p.read(cx).command("restartSession", json!({}));
                }
                s.close_session_info(w, cx);
            },
        );
    }

    pub(super) fn session_info_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.info.open {
            return None;
        }
        let pane_id = self.info.pane?;
        let pane = self.panes.get(&pane_id)?.read(cx);
        let data = self.info.data.as_ref();
        let files_count = items(&pane.files).len();
        let pending_prompts = data
            .map(|d| d.session.pending_prompts.max(pane.pending_prompts))
            .unwrap_or(pane.pending_prompts);
        let short_status = panes::pane_short_status_label(pane);
        let live_detail = pane
            .activity_detail
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let live_badge = panes::status_badge(pane, px(12.5));
        let grid_size = pane.grid_size();

        let tool_mark = data
            .and_then(|d| AgentMark::get(Some(d.session.tool.as_str())))
            .or(pane.mark);
        let subtitle = match data {
            Some(d) => {
                let machine = if d.machine.is_empty() {
                    d.target_id.as_str()
                } else {
                    d.machine.as_str()
                };
                format!("{} on {machine}", d.session.tool.label())
            }
            None => picker::split_session_title(&pane.title)
                .1
                .map(str::to_owned)
                .unwrap_or_else(|| "Managed session".into()),
        };

        let header = row()
            .px(px(16.))
            .py(px(12.))
            .gap(px(10.))
            .border_b_1()
            .border_color(rgb(0x252525))
            .child(
                div()
                    .size(px(30.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .bg(rgb(0x1e1e1e))
                    .border_1()
                    .border_color(rgb(0x2d2d2d))
                    .child(match tool_mark {
                        Some(mark) => mark.icon(17.).into_any_element(),
                        None => lucide_icon(LucideIcon::Info)
                            .size(px(15.))
                            .text_color(rgb(TEXT))
                            .into_any_element(),
                    }),
            )
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(2.))
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .gap(px(8.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(self.info.title.clone()),
                            )
                            .child(
                                row()
                                    .flex_none()
                                    .max_w(px(160.))
                                    .gap(px(5.))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(999.))
                                    .bg(rgb(0x1c1c1c))
                                    .border_1()
                                    .border_color(rgb(0x2b2b2b))
                                    .children(live_badge)
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(11.))
                                            .text_color(rgb(0xd4d4d8))
                                            .child(short_status.clone()),
                                    ),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .gap(px(6.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(rgb(MUTED))
                                    .child(subtitle),
                            )
                            .when_some(data, |el, d| {
                                el.child(pill(
                                    format!("rev {}", d.session.config.revision),
                                    MUTED,
                                    0x1b1b1b,
                                    0x292929,
                                ))
                            }),
                    ),
            )
            .child(
                div()
                    .id("refresh-session-info")
                    .role(gpui::accesskit::Role::Button)
                    .focusable()
                    .tab_stop(true)
                    .size(px(30.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .items_center()
                    .rounded(px(5.))
                    .text_color(rgba(0xffffffa6))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(0xffffff18)).text_color(rgb(0xf0f0f0)))
                    .tooltip(|w, cx| Tooltip::text("Refresh session info", w, cx))
                    .on_click(cx.listener(|s, _, _, cx| s.refresh_session_info(cx)))
                    .child(if self.info.loading {
                        Icon::new(LucideIcon::RefreshCw)
                            .size(IconSize::Sm)
                            .color(rgb(MUTED))
                            .spin()
                            .into_any_element()
                    } else {
                        lucide_icon(LucideIcon::RefreshCw)
                            .size(px(15.))
                            .into_any_element()
                    }),
            )
            .child(
                icon("close-session-info", LucideIcon::X, cx, |s, w, cx| {
                    s.close_session_info(w, cx);
                })
                .tooltip(|w, cx| Tooltip::text("Close (Esc)", w, cx)),
            );

        let todo_label = if pending_prompts > 0 {
            format!("TODO ({pending_prompts})")
        } else {
            "TODO".into()
        };
        let files_label = if files_count > 0 {
            format!("Files ({files_count})")
        } else {
            "Files".into()
        };

        let quick_actions = row()
            .px(px(16.))
            .py(px(8.))
            .gap(px(6.))
            .bg(rgb(0x101010))
            .border_b_1()
            .border_color(rgb(0x222222))
            .child(
                Button::new("info-edit-session")
                    .secondary()
                    .size(ComponentSize::Xs)
                    .leading_icon(LucideIcon::Settings2)
                    .label("Edit")
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.close_session_info(w, cx);
                        s.open_edit_session(pane_id, w, cx);
                    })),
            )
            .child(
                Button::new("info-open-todo")
                    .secondary()
                    .size(ComponentSize::Xs)
                    .leading_icon(LucideIcon::ListTodo)
                    .label(todo_label)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.open_session_todo(pane_id, w, cx);
                    })),
            )
            .child(
                Button::new("info-open-files")
                    .secondary()
                    .size(ComponentSize::Xs)
                    .leading_icon(LucideIcon::Files)
                    .label(files_label)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.close_session_info(w, cx);
                        s.open_files(pane_id, w, cx);
                    })),
            )
            .child(
                Button::new("info-fork-session")
                    .secondary()
                    .size(ComponentSize::Xs)
                    .leading_icon(LucideIcon::GitFork)
                    .label("Fork")
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.close_session_info(w, cx);
                        s.open_fork_session(pane_id, w, cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("info-copy-json")
                    .outline()
                    .size(ComponentSize::Xs)
                    .leading_icon(LucideIcon::Braces)
                    .label("Copy JSON")
                    .disabled(data.is_none())
                    .tooltip_text("Copy session info as JSON")
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.copy_session_info_json(cx);
                    })),
            );

        let error_banner = (!self.info.error.is_empty()).then(|| {
            row()
                .mx(px(16.))
                .mt(px(12.))
                .px(px(12.))
                .py(px(9.))
                .gap(px(8.))
                .rounded(px(8.))
                .bg(rgb(0x2a1414))
                .border_1()
                .border_color(rgb(0x5c2626))
                .child(
                    lucide_icon(LucideIcon::CircleExclamationPoint)
                        .size(px(15.))
                        .text_color(rgb(0xf87171)),
                )
                .child(text(self.info.error.clone(), 12.5, 0xfecaca).flex_1())
                .child(
                    Button::new("info-retry")
                        .secondary()
                        .size(ComponentSize::Xs)
                        .label("Retry")
                        .on_click(cx.listener(|s, _, _, cx| s.refresh_session_info(cx))),
                )
        });

        let body = if self.info.loading && data.is_none() {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(
                    Icon::new(LucideIcon::LoaderCircle)
                        .size(IconSize::Md)
                        .color(rgb(MUTED))
                        .spin(),
                )
                .child(text("Loading session info…", 13., MUTED))
                .into_any_element()
        } else if let Some(d) = data {
            self.render_session_info_sections(
                d,
                &short_status,
                live_detail,
                pane.bell,
                grid_size,
                files_count,
                pending_prompts,
                cx,
            )
        } else {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(text("Session details are unavailable.", 13., MUTED))
                .into_any_element()
        };

        Some(
            div()
                .id("session-info-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x0000005c))
                .flex()
                .flex_row()
                .justify_end()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| s.close_session_info(w, cx)),
                )
                .child(
                    col()
                        .id("session-info-drawer")
                        .track_focus(&self.info.focus)
                        .w(px(580.))
                        .max_w(relative(0.92))
                        .h_full()
                        .bg(rgb(0x131313))
                        .border_l_1()
                        .border_color(rgb(0x282828))
                        .shadow_lg()
                        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                        .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                            if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                                s.close_session_info(w, cx);
                                w.prevent_default();
                                cx.stop_propagation();
                            }
                        }))
                        .child(header)
                        .child(quick_actions)
                        .children(error_banner)
                        .child(body),
                )
                .into_any_element(),
        )
    }

    fn render_session_info_sections(
        &self,
        d: &SessionInfoPayload,
        short_status: &str,
        live_detail: Option<&str>,
        bell: bool,
        grid_size: Option<(u16, u16)>,
        files_count: usize,
        pending_prompts: u32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let session = &d.session;
        let now = chrono::Utc::now();
        let tz = chrono::Local;

        let pending_restart = session
            .running_revision
            .filter(|running| *running != session.config.revision);
        let active_conv = session.conversation.as_deref().and_then(|cid| {
            session
                .conversations
                .iter()
                .find(|c| c.id == cid && c.tool == session.tool)
        });
        let moved_to = active_conv.and_then(|c| c.moved_to.as_ref());

        // --- Banners ---
        let restart_banner = pending_restart.map(|running| {
            row()
                .px(px(12.))
                .py(px(10.))
                .gap(px(10.))
                .rounded(px(8.))
                .bg(rgb(0x28200e))
                .border_1()
                .border_color(rgb(0x5c4618))
                .child(
                    lucide_icon(LucideIcon::TriangleExclamationPoint)
                        .size(px(15.))
                        .text_color(rgb(0xfbbf24)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(rgb(0xfde68a))
                        .child(format!(
                            "Settings updated (running rev {running} → saved rev {}). Restart to apply.",
                            session.config.revision
                        )),
                )
                .child(
                    Button::new("info-restart-now")
                        .secondary()
                        .size(ComponentSize::Xs)
                        .leading_icon(LucideIcon::RotateCcw)
                        .label("Restart now")
                        .on_click(cx.listener(|s, _, w, cx| s.restart_from_session_info(w, cx))),
                )
        });

        let moved_banner = moved_to.map(|target| {
            row()
                .px(px(12.))
                .py(px(9.))
                .gap(px(8.))
                .rounded(px(8.))
                .bg(rgb(0x28200e))
                .border_1()
                .border_color(rgb(0x5c4618))
                .child(
                    lucide_icon(LucideIcon::Info)
                        .size(px(15.))
                        .text_color(rgb(0xfbbf24)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(rgb(0xfde68a))
                        .child(format!(
                            "This conversation continues in “{}”.",
                            target.name
                        )),
                )
        });

        // --- Card 1: Overview ---
        let (proc_label, proc_color) = session_status_label(session);
        let detail_text = live_detail.or_else(|| {
            session
                .activity
                .detail
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
        let status_cell = col()
            .gap(px(4.))
            .child(
                row()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(text(proc_label, 12.5, proc_color).font_weight(FontWeight::MEDIUM))
                    .when(!short_status.is_empty(), |el| {
                        el.child(pill(short_status.to_owned(), 0xd4d4d8, 0x131313, 0x292929))
                    })
                    .when(bell && short_status != "Needs attention", |el| {
                        el.child(pill("Bell rang", 0xfde68a, 0x28200e, 0x5c4618))
                    }),
            )
            .when_some(detail_text, |el, detail| {
                el.child(text(detail.to_owned(), 11.5, MUTED))
            })
            .into_any_element();

        let machine_label = if d.machine.is_empty() {
            d.target_id.clone()
        } else {
            d.machine.clone()
        };
        let machine_cell = row()
            .flex_wrap()
            .gap(px(6.))
            .child(text(machine_label, 12.5, TEXT))
            .when(!d.machine.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(rgb(0x111111))
                        .border_1()
                        .border_color(rgb(0x252525))
                        .font_family(crate::terminal::FAMILY)
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .child(d.target_id.clone()),
                )
            })
            .into_any_element();

        let account_line = (!d.is_local_server)
            .then(|| {
                match (
                    d.account_name.trim(),
                    d.account_email.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                ) {
                    ("", None) => None,
                    (name, Some(email)) if !name.is_empty() && name != email => {
                        Some(format!("Signed in as {name} ({email})"))
                    }
                    (_, Some(email)) => Some(format!("Signed in as {email}")),
                    (name, None) => Some(format!("Signed in as {name}")),
                }
            })
            .flatten();

        let server_cell = col()
            .gap(px(2.))
            .child(
                row()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(text(d.server_name.clone(), 12.5, TEXT).font_weight(FontWeight::MEDIUM))
                    .when(d.is_local_server, |el| {
                        el.child(pill("Local", MUTED, 0x131313, 0x292929))
                    }),
            )
            .when(d.server_name != d.origin, |el| {
                el.child(mono_value(d.origin.clone(), MUTED))
            })
            .when_some(account_line, |el, line| el.child(text(line, 11.5, MUTED)))
            .into_any_element();

        let delivery_label = match session.delivery {
            DeliveryMode::Auto => "Auto-type messages",
            DeliveryMode::Manual => "Manual delivery",
        };
        let mut terminal_chips = vec![
            pill(delivery_label, 0xd4d4d8, 0x131313, 0x292929),
            pill(
                format!(
                    "{files_count} {}",
                    if files_count == 1 { "file" } else { "files" }
                ),
                0xd4d4d8,
                0x131313,
                0x292929,
            ),
            pill(
                format!("{pending_prompts} TODO"),
                if pending_prompts > 0 { 0xfde68a } else { 0xd4d4d8 },
                0x131313,
                if pending_prompts > 0 { 0x4d3c16 } else { 0x292929 },
            ),
        ];
        if let Some((cols, rows)) = grid_size {
            terminal_chips.insert(0, pill(format!("{cols} × {rows}"), 0xd4d4d8, 0x131313, 0x292929));
        }

        let time_tile = |label: &'static str, ts: Option<&str>| {
            let (primary, secondary) = match ts {
                Some(raw) if !raw.is_empty() => {
                    let (abs, rel) = format_timestamp_parts(raw, now, &tz);
                    match rel {
                        Some(rel) => (rel, Some(abs)),
                        None => (abs, None),
                    }
                }
                _ => ("—".to_owned(), None),
            };
            col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(text(label, 11., MUTED))
                .child(text(primary, 12.5, TEXT).font_weight(FontWeight::MEDIUM))
                .when_some(secondary, |el, abs| {
                    el.child(
                        div()
                            .font_family(crate::terminal::FAMILY)
                            .text_size(px(11.))
                            .text_color(rgb(0x7c7c7c))
                            .child(abs),
                    )
                })
        };

        let overview_card = info_card()
            .child(kv_row("Status", status_cell, None))
            .child(info_divider())
            .child(kv_row(
                "Directory",
                mono_value(session.root_dir.clone(), TEXT).into_any_element(),
                Some(
                    copy_icon_button(
                        "info-copy-dir",
                        "Copy project directory",
                        "project directory".into(),
                        session.root_dir.clone(),
                        cx,
                    )
                    .into_any_element(),
                ),
            ))
            .child(info_divider())
            .child(kv_row(
                "Machine",
                machine_cell,
                Some(
                    copy_icon_button(
                        "info-copy-target",
                        "Copy machine ID",
                        "machine ID".into(),
                        d.target_id.clone(),
                        cx,
                    )
                    .into_any_element(),
                ),
            ))
            .child(info_divider())
            .child(kv_row(
                "Server",
                server_cell,
                Some(
                    copy_icon_button(
                        "info-copy-origin",
                        "Copy server URL",
                        "server URL".into(),
                        d.origin.clone(),
                        cx,
                    )
                    .into_any_element(),
                ),
            ))
            .child(info_divider())
            .child(kv_row(
                "Session ID",
                mono_value(session.id.clone(), 0xd4d4d8).into_any_element(),
                Some(
                    copy_icon_button(
                        "info-copy-id",
                        "Copy session ID",
                        "session ID".into(),
                        session.id.clone(),
                        cx,
                    )
                    .into_any_element(),
                ),
            ))
            .child(info_divider())
            .child(kv_row(
                "Terminal",
                row().flex_wrap().gap(px(6.)).children(terminal_chips).into_any_element(),
                None,
            ))
            .child(info_divider())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .w_full()
                    .px(px(13.))
                    .py(px(10.))
                    .gap(px(12.))
                    .bg(rgb(0x141414))
                    .child(time_tile("Created", Some(session.created_at.as_str())))
                    .child(time_tile("Last activity", session.last_activity_at()))
                    .child(time_tile(
                        "Last connected",
                        session.last_connected_at.as_deref(),
                    )),
            );

        let overview_section = col()
            .gap(px(8.))
            .child(section_heading(LucideIcon::Layers, "Overview", None))
            .child(overview_card);

        // --- Card 2: Runtime & Configuration ---
        let launch = &session.config.launch;
        let revision_text = match session.running_revision {
            Some(running) if running != session.config.revision => {
                format!("running rev {running} · saved rev {}", session.config.revision)
            }
            Some(running) => format!("rev {running}"),
            None => format!("rev {} (stopped)", session.config.revision),
        };
        let tool_cell = row()
            .flex_wrap()
            .gap(px(6.))
            .children(AgentMark::get(Some(session.tool.as_str())).map(|m| m.icon(14.)))
            .child(text(session.tool.label(), 12.5, TEXT).font_weight(FontWeight::MEDIUM))
            .child(text(format!("· {revision_text}"), 12., MUTED))
            .into_any_element();

        let provider_cell = match (&d.provider, launch.provider.as_deref()) {
            (Some(p), _) => col()
                .gap(px(2.))
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(text(p.name.clone(), 12.5, TEXT).font_weight(FontWeight::MEDIUM))
                        .child(pill(p.api.clone(), MUTED, 0x131313, 0x292929)),
                )
                .child(mono_value(
                    if !p.base_url.is_empty() {
                        p.base_url.clone()
                    } else {
                        p.summary.clone()
                    },
                    MUTED,
                ))
                .into_any_element(),
            (None, Some(id)) => mono_value(id.to_owned(), TEXT).into_any_element(),
            (None, None) => text("Default", 12.5, MUTED).into_any_element(),
        };

        let model_cell = match (
            launch.model.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            d.provider
                .as_ref()
                .and_then(|p| p.model.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            (Some(model), _) => mono_value(model.to_owned(), TEXT).into_any_element(),
            (None, Some(provider_model)) => row()
                .flex_wrap()
                .gap(px(6.))
                .child(mono_value(provider_model.to_owned(), TEXT))
                .child(text("(provider default)", 11.5, MUTED))
                .into_any_element(),
            (None, None) => text("Tool default", 12.5, MUTED).into_any_element(),
        };

        let mut runtime_card = info_card()
            .child(kv_row("Coding tool", tool_cell, None))
            .child(info_divider())
            .child(kv_row("Provider", provider_cell, None))
            .child(info_divider())
            .child(kv_row("Model", model_cell, None));

        if let Some(tokens) = launch.context_window {
            let short = format_context_window(tokens);
            let formatted = format_thousands(tokens as usize);
            let ctx_cell = row()
                .flex_wrap()
                .gap(px(6.))
                .child(mono_value(short, TEXT))
                .child(text(format!("({formatted} tokens)"), 11.5, MUTED))
                .into_any_element();
            runtime_card = runtime_card
                .child(info_divider())
                .child(kv_row("Max context", ctx_cell, None));
        }

        if let Some(effort) = launch
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            runtime_card = runtime_card
                .child(info_divider())
                .child(kv_row("Reasoning effort", mono_value(effort, TEXT).into_any_element(), None));
        }

        if let Some(mode) = launch.mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            runtime_card = runtime_card
                .child(info_divider())
                .child(kv_row("Mode", mono_value(mode.to_owned(), TEXT).into_any_element(), None));
        }

        if let Some(proxy_id) = launch.proxy.as_deref() {
            let proxy_cell = match &d.proxy {
                Some(p) => col()
                    .gap(px(2.))
                    .child(
                        row()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(text(p.name.clone(), 12.5, TEXT).font_weight(FontWeight::MEDIUM))
                            .child(pill(p.kind.to_ascii_uppercase(), MUTED, 0x131313, 0x292929)),
                    )
                    .child(mono_value(
                        if p.summary.is_empty() {
                            format!("{}:{}", p.host, p.port)
                        } else {
                            p.summary.clone()
                        },
                        MUTED,
                    ))
                    .into_any_element(),
                None => mono_value(proxy_id.to_owned(), TEXT).into_any_element(),
            };
            runtime_card = runtime_card
                .child(info_divider())
                .child(kv_row("Proxy", proxy_cell, None));
        }

        if !launch.args.trim().is_empty() {
            let args = launch.args.trim().to_owned();
            runtime_card = runtime_card.child(info_divider()).child(kv_row(
                "Extra args",
                div()
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .bg(rgb(0x0e0e0e))
                    .border_1()
                    .border_color(rgb(0x242424))
                    .child(mono_value(args.clone(), TEXT))
                    .into_any_element(),
                Some(
                    copy_icon_button(
                        "info-copy-args",
                        "Copy extra arguments",
                        "extra arguments".into(),
                        args,
                        cx,
                    )
                    .into_any_element(),
                ),
            ));
        }

        if !d.start_command.is_empty() {
            let cmd = d.start_command.clone();
            let cmd_cell = col()
                .gap(px(4.))
                .child(
                    div()
                        .w_full()
                        .px(px(9.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgb(0x0d0d0d))
                        .border_1()
                        .border_color(rgb(0x242424))
                        .child(mono_value(cmd.clone(), 0xd4d4d8)),
                )
                .when(!d.start_command_note.is_empty(), |el| {
                    el.child(text(d.start_command_note.clone(), 11.5, MUTED))
                })
                .into_any_element();
            runtime_card = runtime_card.child(info_divider()).child(kv_row(
                "Start command",
                cmd_cell,
                Some(
                    copy_icon_button(
                        "info-copy-cmd",
                        "Copy start command",
                        "start command".into(),
                        cmd,
                        cx,
                    )
                    .into_any_element(),
                ),
            ));
        }

        if let Some(instructions) = launch
            .instructions
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let count = instructions.chars().count();
            let owned = instructions.to_owned();
            let instr_cell = col()
                .gap(px(5.))
                .child(text(format!("{} chars", format_thousands(count)), 11., MUTED))
                .child(
                    div()
                        .id("info-instructions-scroll")
                        .w_full()
                        .max_h(px(140.))
                        .overflow_y_scroll()
                        .px(px(9.))
                        .py(px(7.))
                        .rounded(px(6.))
                        .bg(rgb(0x0d0d0d))
                        .border_1()
                        .border_color(rgb(0x242424))
                        .text_size(px(12.))
                        .text_color(rgb(0xd4d4d8))
                        .child(owned.clone()),
                )
                .into_any_element();
            runtime_card = runtime_card.child(info_divider()).child(kv_row(
                "Instructions",
                instr_cell,
                Some(
                    copy_icon_button(
                        "info-copy-instructions",
                        "Copy instructions",
                        "instructions".into(),
                        owned,
                        cx,
                    )
                    .into_any_element(),
                ),
            ));
        }

        if !launch.mcp_servers.is_empty() {
            let mut mcp_rows = col().gap(px(6.)).w_full();
            for (idx, (name, server)) in launch.mcp_servers.iter().enumerate() {
                let (badge, target) = match server {
                    McpServer::Stdio(s) => {
                        let mut parts = vec![s.command.clone()];
                        if let Some(args) = &s.args {
                            parts.extend(args.iter().cloned());
                        }
                        ("stdio", parts.join(" "))
                    }
                    McpServer::Http(h) => ("http", h.url.clone()),
                };
                mcp_rows = mcp_rows.child(
                    row()
                        .w_full()
                        .px(px(9.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgb(0x111111))
                        .border_1()
                        .border_color(rgb(0x242424))
                        .gap(px(8.))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    row()
                                        .gap(px(6.))
                                        .child(
                                            text(name.clone(), 12., TEXT)
                                                .font_weight(FontWeight::MEDIUM),
                                        )
                                        .child(pill(badge, MUTED, 0x1b1b1b, 0x2c2c2c)),
                                )
                                .child(mono_value(target.clone(), MUTED)),
                        )
                        .child(copy_icon_button(
                            ("info-copy-mcp", idx),
                            "Copy MCP target",
                            format!("MCP server {name}"),
                            target,
                            cx,
                        )),
                );
            }
            runtime_card = runtime_card.child(info_divider()).child(kv_row(
                "MCP servers",
                mcp_rows.into_any_element(),
                None,
            ));
        }

        if !launch.env.is_empty() {
            let has_sensitive = launch.env.keys().any(|k| is_sensitive_env_key(k));
            let reveal = self.info.reveal_secrets;
            let mut env_list = col().gap(px(5.)).w_full();
            if has_sensitive {
                env_list = env_list.child(
                    row()
                        .justify_between()
                        .child(text(
                            format!(
                                "{} {}",
                                launch.env.len(),
                                if launch.env.len() == 1 { "variable" } else { "variables" }
                            ),
                            11.,
                            MUTED,
                        ))
                        .child(
                            Button::new("info-toggle-secrets")
                                .ghost()
                                .size(ComponentSize::Xs)
                                .leading_icon(if reveal {
                                    LucideIcon::EyeOff
                                } else {
                                    LucideIcon::Eye
                                })
                                .label(if reveal { "Hide secrets" } else { "Show secrets" })
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.info.reveal_secrets = !s.info.reveal_secrets;
                                    cx.notify();
                                })),
                        ),
                );
            }
            for (idx, (k, v)) in launch.env.iter().enumerate() {
                let sensitive = is_sensitive_env_key(k);
                let shown = if sensitive && !reveal {
                    "••••••••".to_owned()
                } else {
                    v.clone()
                };
                env_list = env_list.child(
                    row()
                        .w_full()
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(px(6.))
                        .bg(rgb(0x111111))
                        .border_1()
                        .border_color(rgb(0x242424))
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(crate::terminal::FAMILY)
                                .text_size(px(11.5))
                                .child(
                                    row()
                                        .flex_wrap()
                                        .child(div().text_color(rgb(0x93c5fd)).child(k.clone()))
                                        .child(div().text_color(rgb(MUTED)).child("="))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_color(rgb(if sensitive && !reveal {
                                                    MUTED
                                                } else {
                                                    TEXT
                                                }))
                                                .child(shown),
                                        ),
                                ),
                        )
                        .child(copy_icon_button(
                            ("info-copy-env", idx),
                            "Copy value",
                            k.clone(),
                            v.clone(),
                            cx,
                        )),
                );
            }
            runtime_card = runtime_card.child(info_divider()).child(kv_row(
                "Environment",
                env_list.into_any_element(),
                None,
            ));
        }

        let runtime_section = col()
            .gap(px(8.))
            .child(section_heading(
                LucideIcon::SlidersHorizontal,
                "Runtime & Configuration",
                None,
            ))
            .child(runtime_card);

        // --- Card 3: Conversations & Storage ---
        let resume_cell = match session.conversation.as_deref().filter(|s| !s.is_empty()) {
            Some(cid) => mono_value(cid.to_owned(), TEXT).into_any_element(),
            None => text("Fresh conversation on next start", 12.5, MUTED).into_any_element(),
        };
        let resume_copy = session
            .conversation
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|cid| {
                copy_icon_button(
                    "info-copy-conv",
                    "Copy conversation ID",
                    "conversation ID".into(),
                    cid.to_owned(),
                    cx,
                )
                .into_any_element()
            });

        let mut history_card = info_card().child(kv_row("Resume ID", resume_cell, resume_copy));

        if !session.conversations.is_empty() {
            let mut conv_rows = col().gap(px(6.)).w_full();
            for (idx, conv) in session.conversations.iter().rev().enumerate() {
                let is_active = session.conversation.as_deref() == Some(conv.id.as_str())
                    && conv.tool == session.tool;
                let (abs, rel) = format_timestamp_parts(&conv.started_at, now, &tz);
                let when = match rel {
                    Some(rel) => format!("{rel} · {abs}"),
                    None => abs,
                };
                conv_rows = conv_rows.child(
                    row()
                        .w_full()
                        .px(px(9.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgb(if is_active { 0x161d17 } else { 0x111111 }))
                        .border_1()
                        .border_color(rgb(if is_active { 0x28432d } else { 0x242424 }))
                        .gap(px(8.))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    row()
                                        .flex_wrap()
                                        .gap(px(6.))
                                        .children(
                                            AgentMark::get(Some(conv.tool.as_str()))
                                                .map(|m| m.icon(13.)),
                                        )
                                        .child(text(conv.tool.label(), 12., TEXT))
                                        .when(is_active, |el| {
                                            el.child(pill("Active", 0x86efac, 0x122619, 0x22543d))
                                        })
                                        .when_some(conv.moved_to.as_ref(), |el, moved| {
                                            el.child(pill(
                                                format!("Moved → {}", moved.name),
                                                0xfde68a,
                                                0x28200e,
                                                0x5c4618,
                                            ))
                                        }),
                                )
                                .child(mono_value(conv.id.clone(), 0xd4d4d8))
                                .child(text(when, 11., MUTED)),
                        )
                        .child(copy_icon_button(
                            ("info-copy-hist-conv", idx),
                            "Copy conversation ID",
                            "conversation ID".into(),
                            conv.id.clone(),
                            cx,
                        )),
                );
            }
            history_card = history_card.child(info_divider()).child(kv_row(
                "History",
                conv_rows.into_any_element(),
                None,
            ));
        }

        if !session.storage.is_empty() {
            let mut storage_rows = col().gap(px(6.)).w_full();
            for (idx, (k, path)) in session.storage.iter().enumerate() {
                storage_rows = storage_rows.child(
                    row()
                        .w_full()
                        .px(px(9.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgb(0x111111))
                        .border_1()
                        .border_color(rgb(0x242424))
                        .gap(px(8.))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .min_w_0()
                                        .font_family(crate::terminal::FAMILY)
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(MUTED))
                                        .child(k.clone()),
                                )
                                .child(mono_value(path.clone(), 0xd4d4d8)),
                        )
                        .child(copy_icon_button(
                            ("info-copy-storage", idx),
                            "Copy storage path",
                            k.clone(),
                            path.clone(),
                            cx,
                        )),
                );
            }
            history_card = history_card.child(info_divider()).child(kv_row(
                "Storage",
                storage_rows.into_any_element(),
                None,
            ));
        }

        let conv_badge = (!session.conversations.is_empty())
            .then(|| session.conversations.len().to_string());
        let history_section = col()
            .gap(px(8.))
            .child(section_heading(
                LucideIcon::RotateCcwClock,
                "Conversations & Storage",
                conv_badge,
            ))
            .child(history_card);

        div()
            .id("session-info-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.info.scroll)
            .px(px(16.))
            .py(px(14.))
            .child(
                col()
                    .w_full()
                    .gap(px(18.))
                    .children(restart_banner)
                    .children(moved_banner)
                    .child(overview_section)
                    .child(runtime_section)
                    .child(history_section),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{format_timestamp_parts, is_sensitive_env_key};

    #[test]
    fn sensitive_env_detection_flags_credentials_and_keeps_normal_vars() {
        assert!(is_sensitive_env_key("OPENAI_API_KEY"));
        assert!(is_sensitive_env_key("GITHUB_TOKEN"));
        assert!(is_sensitive_env_key("db_password"));
        assert!(is_sensitive_env_key("AWS_SECRET_ACCESS_KEY"));
        assert!(is_sensitive_env_key("MY_AUTH_HEADER"));
        assert!(!is_sensitive_env_key("RUST_LOG"));
        assert!(!is_sensitive_env_key("NODE_ENV"));
        assert!(!is_sensitive_env_key("HTTP_PROXY"));
    }

    #[test]
    fn timestamp_formatting_returns_local_time_and_relative_age() {
        let zone = chrono::FixedOffset::east_opt(8 * 60 * 60).unwrap();
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let (abs, rel) = format_timestamp_parts("2026-12-25T09:45:00Z", now, &zone);
        assert_eq!(abs, "2026-12-25 17:45");
        assert_eq!(rel.as_deref(), Some("15m ago"));

        let (abs_old, rel_old) = format_timestamp_parts("2026-12-22T10:00:00Z", now, &zone);
        assert_eq!(abs_old, "2026-12-22 18:00");
        assert_eq!(rel_old.as_deref(), Some("3d ago"));
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod ui_test {
    use super::*;
    use crate::prefs::{Preferences, ShellProfile};
    use std::path::PathBuf;

    #[core::prelude::v1::test]
    fn session_info_ui_and_screenshot() -> anyhow::Result<()> {
        let mut test = HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(gpui::icons::LucideAssetSource::new()),
            gpui_platform::current_headless_renderer,
        );
        test.update(|cx| {
            cx.set_reduce_motion(true);
            crate::init(cx);
            cx.set_global(crate::hub::Hub {
                bridge: None,
                prefs: Some(Preferences {
                    sound: false,
                    notifications: NotificationLevel::Off,
                    profiles: vec![ShellProfile {
                        id: "sh".into(),
                        name: "Local shell".into(),
                        executable: "/bin/sh".into(),
                        args: vec![],
                    }],
                    ..Default::default()
                }),
                accounts: Value::Null,
                error: String::new(),
            });
        });

        let (bridge, commands) = Bridge::recording();
        let height = std::env::var("OUTPOST_SESSION_INFO_HEIGHT")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(820.);
        let window = test.open_window(size(px(1200.), px(height)), |w, cx| {
            cx.new(|cx| {
                let mut s = Workspace::new(false, w, cx);
                s.traffic_lights = false;
                s.bridge = Some(bridge);
                s
            })
        })?;

        let render = |test: &mut HeadlessAppContext| -> anyhow::Result<()> {
            test.run_until_parked();
            test.update_window(window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
            test.run_until_parked();
            test.update_window(window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
            Ok(())
        };

        let pane_id = test.update_window(window.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            ws.update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "opened",
                        "pane": 1,
                        "window": s.id,
                        "title": "billing-api · Ubuntu (WSL)",
                        "tool": "codex",
                        "server": "http://127.0.0.1:6620",
                        "session": "http://127.0.0.1:6620/acct/machine-wsl/22222222-2222-4222-8222-222222222222"
                    }),
                    w,
                    cx,
                );
                let id = s.tabs[0].active;
                s.panes[&id].update(cx, |p, cx| {
                    p.connection = ConnectionState::Connected;
                    p.activity = "working".into();
                    p.activity_detail = Some(
                        "Feeding the real modifier state from the Windows hook and the demo into the live session".into(),
                    );
                    p.pending_prompts = 2;
                    p.files = json!([
                        { "id": "f1", "name": "trace.log", "size": 1024, "mediaType": "text/plain" },
                        { "id": "f2", "name": "arch.png", "size": 4096, "mediaType": "image/png" }
                    ]);
                    p.feed(
                        b"\x1b[1;36m>\x1b[0m cargo test -p billing-api\r\n\x1b[32mtest result: ok. 42 passed\x1b[0m\r\n",
                        cx,
                    );
                });
                id
            })
        })?;
        render(&mut test)?;
        while commands.try_recv().is_ok() {}

        // Open Session Info via keyboard shortcut.
        let shortcut = if cfg!(target_os = "macos") {
            "cmd-i"
        } else {
            "ctrl-shift-i"
        };
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_keystroke(Keystroke::parse(shortcut).unwrap(), cx);
        })?;
        render(&mut test)?;

        let seq = test.update_window(window.into(), |root, _, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(s.info.open, "shortcut must open Session Info drawer");
            assert_eq!(s.info.pane, Some(pane_id));
            assert!(s.info.loading);
            s.info.load_seq
        })?;
        let mut requested = false;
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "sessionInfo" && cmd["pane"] == 1 && cmd["seq"] == seq {
                requested = true;
            }
        }
        assert!(requested, "opening Session Info must dispatch sessionInfo command");

        // Populate rich session info payload from the service.
        let mut payload: Value = serde_json::from_str(
            r#"{
                "event": "sessionInfo",
                "pane": 1,
                "seq": 0,
                "origin": "http://127.0.0.1:6620",
                "serverName": "Local Outpost",
                "isLocalServer": true,
                "accountName": "ke-wang",
                "accountEmail": null,
                "targetId": "41d94bea-300c-477e-af52-9c1be8aeade8",
                "machine": "Ubuntu (WSL · root)",
                "startCommand": "codex resume 019d3e1a-8b92-7a41-a210-6f3c8e211b90 -m gpt-5.4 --search",
                "startCommandNote": "Resumes the active Codex thread with your saved model and flags.",
                "provider": {
                    "id": "prov-internal",
                    "name": "Internal Gateway",
                    "api": "openai-responses",
                    "baseUrl": "https://gateway.internal.example/v1",
                    "model": "gpt-5.4",
                    "summary": "OpenAI Responses · https://gateway.internal.example/v1"
                },
                "proxy": {
                    "id": "proxy-corp",
                    "name": "Corp Egress",
                    "type": "http",
                    "host": "proxy.internal.example",
                    "port": 8080,
                    "tls": false,
                    "summary": "http://proxy.internal.example:8080"
                },
                "session": {
                    "id": "22222222-2222-4222-8222-222222222222",
                    "name": "billing-api",
                    "tool": "codex",
                    "rootDir": "/root/dev/billing-api",
                    "createdAt": "2026-12-20T08:30:00Z",
                    "lastConnectedAt": "2026-12-25T09:10:00Z",
                    "storage": { "CODEX_HOME": "/root/.codex" },
                    "delivery": "auto",
                    "config": {
                        "revision": 4,
                        "instructions": "Keep changes minimal, run cargo test before committing, and summarize diffs cleanly.",
                        "model": "gpt-5.4",
                        "mode": "workspace-write",
                        "mcpServers": {
                            "postgres": {
                                "type": "stdio",
                                "command": "npx",
                                "args": ["-y", "@modelcontextprotocol/server-postgres"]
                            },
                            "docs": {
                                "type": "http",
                                "url": "https://docs.internal.example/mcp"
                            }
                        },
                        "args": "--search",
                        "env": {
                            "RUST_LOG": "info",
                            "OPENAI_API_KEY": "sk-super-secret-value"
                        },
                        "proxy": "proxy-corp",
                        "provider": "prov-internal"
                    },
                    "conversation": "019d3e1a-8b92-7a41-a210-6f3c8e211b90",
                    "conversations": [
                        {
                            "id": "019d2b00-1111-7000-8000-000000000001",
                            "tool": "claude",
                            "startedAt": "2026-12-20T08:35:00Z",
                            "movedTo": { "id": "33333333-3333-4333-8333-333333333333", "name": "billing-api (fork)" }
                        },
                        {
                            "id": "019d3e1a-8b92-7a41-a210-6f3c8e211b90",
                            "tool": "codex",
                            "startedAt": "2026-12-24T14:20:00Z",
                            "movedTo": null
                        }
                    ],
                    "status": "attached",
                    "driver": "terminal",
                    "runningRevision": 3,
                    "activity": {
                        "state": "idle",
                        "blockedKind": null,
                        "progress": null,
                        "updatedAt": "2026-12-25T09:15:00Z",
                        "completionId": null,
                        "detail": null,
                        "observation": "current",
                        "observedAt": null
                    },
                    "pendingPrompts": 2
                }
            }"#,
        )?;
        payload["seq"] = json!(seq);

        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                // Stale response with wrong seq must be ignored.
                let mut stale = payload.clone();
                stale["seq"] = json!(seq + 99);
                s.event(stale, w, cx);
                assert!(s.info.data.is_none(), "stale seq response must be ignored");

                s.event(payload, w, cx);
                assert!(s.info.data.is_some());
                assert!(!s.info.loading);
                assert!(s.info.error.is_empty());
            });
        })?;
        render(&mut test)?;

        if let Some(dir) = std::env::var_os("OUTPOST_SESSION_INFO_SCREENSHOT") {
            let path = PathBuf::from(dir);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            test.capture_screenshot(window.into())?.save(&path)?;
        }

        // Copy JSON masks sensitive env values by default, and reveals them once toggled.
        test.update_window(window.into(), |root, _, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            ws.update(cx, |s, cx| s.copy_session_info_json(cx));
            let masked = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
            assert!(masked.contains("\"OPENAI_API_KEY\": \"<masked>\""));
            assert!(!masked.contains("sk-super-secret-value"));
            assert!(masked.contains("\"RUST_LOG\": \"info\""));

            ws.update(cx, |s, cx| {
                s.info.reveal_secrets = true;
                s.copy_session_info_json(cx);
            });
            let unmasked = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
            assert!(unmasked.contains("sk-super-secret-value"));
        })?;

        // Switching to Session TODO cleanly closes Session Info, and pressing the info
        // shortcut switches right back without leaving both drawers open.
        let todo_shortcut = if cfg!(target_os = "macos") {
            "cmd-shift-l"
        } else {
            "ctrl-shift-l"
        };
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_keystroke(Keystroke::parse(todo_shortcut).unwrap(), cx);
        })?;
        render(&mut test)?;
        test.update_window(window.into(), |root, _, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(s.todo.open, "TODO shortcut must open TODO drawer");
            assert!(!s.info.open, "opening TODO must close Session Info");
        })?;

        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_keystroke(Keystroke::parse(shortcut).unwrap(), cx);
        })?;
        render(&mut test)?;
        test.update_window(window.into(), |root, _, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(s.info.open, "info shortcut must reopen Session Info");
            assert!(!s.todo.open, "opening Session Info must close TODO");
        })?;

        // Error response updates inline error state without crashing.
        let err_seq = test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().read(cx).info.load_seq
        })?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "sessionInfoError",
                        "pane": 1,
                        "seq": err_seq,
                        "message": "Target offline"
                    }),
                    w,
                    cx,
                );
            });
        })?;
        render(&mut test)?;
        test.update_window(window.into(), |root, _, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert_eq!(s.info.error, "Target offline");
            assert!(!s.info.loading);
        })?;

        // Escape closes Session Info and restores focus to the terminal pane.
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
        })?;
        render(&mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(!s.info.open, "Escape must close Session Info");
            assert!(!s.info.reveal_secrets, "closing must reset reveal_secrets");
            assert!(
                s.panes[&pane_id].read(cx).focus.is_focused(w),
                "closing Session Info must restore terminal focus"
            );
            w.remove_window();
        })?;
        test.run_until_parked();
        Ok(())
    }
}

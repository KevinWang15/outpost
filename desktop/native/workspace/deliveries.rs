use super::*;
use gpui::icons::{Icon, IconSize};
use outpost_protocol::terminal::PendingDelivery;
use std::collections::HashSet;

pub(super) struct PendingDeliveriesState {
    pub(super) open: bool,
    pub(super) pane: Option<Id>,
    pub(super) title: String,
    pub(super) loading: bool,
    pub(super) loaded: bool,
    pub(super) items: Vec<PendingDelivery>,
    pub(super) deleting: HashSet<String>,
    pub(super) error: String,
    pub(super) load_seq: u64,
    scroll: ScrollHandle,
    pub(super) focus: FocusHandle,
}

impl PendingDeliveriesState {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            open: false,
            pane: None,
            title: String::new(),
            loading: false,
            loaded: false,
            items: Vec::new(),
            deleting: HashSet::new(),
            error: String::new(),
            load_seq: 0,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.open = false;
        self.pane = None;
        self.loading = false;
        self.loaded = false;
        self.items.clear();
        self.deleting.clear();
        self.error.clear();
    }
}

pub(super) fn wait_reason_label(reason: Option<&str>) -> Option<&'static str> {
    match reason {
        Some("manual") => Some("manual mode"),
        Some("busy") => Some("agent busy"),
        Some("draft") => Some("paused for draft"),
        Some("typing") => Some("paused while typing"),
        _ => None,
    }
}

fn pill(label: impl Into<SharedString>, color: u32, bg: u32, border: u32) -> Div {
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
        .text_color(rgb(color))
        .child(label.into())
}

impl Workspace {
    pub(super) fn waiting_delivery_banner(
        &self,
        id: Id,
        pane: &Pane,
        cx: &Context<Self>,
    ) -> AnyElement {
        let count = pane.waiting;
        let count_label = if count == 1 {
            "1 waiting message".to_owned()
        } else {
            format!("{count} waiting messages")
        };
        let reason_label = wait_reason_label(pane.waiting_reason.as_deref());
        let connected = pane.connection == ConnectionState::Connected;

        div()
            .id(("waiting-delivery-banner", id))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .px(px(12.))
            .py(px(6.))
            .bg(rgb(0x161616))
            .border_b_1()
            .border_color(rgb(0x282828))
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(7.))
                    .child(
                        lucide_icon(LucideIcon::Clock)
                            .size(px(13.5))
                            .flex_none()
                            .text_color(rgb(0xf59e0b)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(TEXT))
                            .child(count_label),
                    )
                    .when_some(reason_label, |el, reason| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .child(format!("· {reason}")),
                        )
                    }),
            )
            .child(
                row()
                    .flex_none()
                    .gap(px(6.))
                    .child(
                        Button::new(("view-pending-deliveries", id))
                            .secondary()
                            .size(ComponentSize::Xs)
                            .leading_icon(LucideIcon::MessageSquareText)
                            .label("View pending")
                            .tooltip_text("View pending messages in drawer")
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.open_pending_deliveries(id, w, cx);
                            })),
                    )
                    .child(
                        Button::new(("deliver-waiting-now", id))
                            .secondary()
                            .size(ComponentSize::Xs)
                            .leading_icon(LucideIcon::CornerDownLeft)
                            .label("Deliver now")
                            .disabled(!connected)
                            .tooltip_text("Deliver the next waiting message now")
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if let Some(p) = s.panes.get(&id) {
                                    p.read(cx).command("deliver", json!({}));
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn open_pending_deliveries(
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
        if self.info.open {
            self.info.close();
        }
        self.select(id, w, cx);
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        let switching = self.deliveries.pane != Some(id);
        let raw_title = pane.read(cx).title.clone();
        let short_title = picker::split_session_title(&raw_title).0.to_owned();
        self.overlay = None;
        self.deliveries.open = true;
        self.deliveries.pane = Some(id);
        self.deliveries.title = if short_title.is_empty() {
            raw_title
        } else {
            short_title
        };
        if switching {
            self.deliveries.items.clear();
            self.deliveries.deleting.clear();
            self.deliveries.loaded = false;
        }
        self.deliveries.loading = true;
        self.deliveries.error.clear();
        self.deliveries.load_seq += 1;
        let seq = self.deliveries.load_seq;
        pane.read(cx).command("deliveries", json!({ "seq": seq }));
        self.deliveries.focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn refresh_pending_deliveries(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.deliveries.pane else {
            return;
        };
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        self.deliveries.loading = true;
        self.deliveries.error.clear();
        self.deliveries.load_seq += 1;
        let seq = self.deliveries.load_seq;
        pane.read(cx).command("deliveries", json!({ "seq": seq }));
        cx.notify();
    }

    pub(super) fn close_pending_deliveries(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.deliveries.open {
            return;
        }
        self.deliveries.open = false;
        self.deliveries.pane = None;
        self.deliveries.deleting.clear();
        self.restore_focus(w, cx);
        cx.notify();
    }

    pub(super) fn sync_open_pending_deliveries(&mut self, id: Id, cx: &mut Context<Self>) {
        if !self.deliveries.open || self.deliveries.pane != Some(id) {
            return;
        }
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        let (waiting, connected) = {
            let p = pane.read(cx);
            (p.waiting, p.connection == ConnectionState::Connected)
        };
        if waiting == 0 {
            self.deliveries.load_seq += 1;
            self.deliveries.loading = false;
            self.deliveries.loaded = true;
            self.deliveries.items.clear();
            self.deliveries.deleting.clear();
            self.deliveries.error.clear();
            cx.notify();
        } else if connected {
            self.refresh_pending_deliveries(cx);
        }
    }

    pub(super) fn handle_pending_deliveries(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        if !self.deliveries.open || self.deliveries.pane != Some(id) {
            return;
        }
        if let Some(seq) = e["seq"].as_u64()
            && seq != self.deliveries.load_seq
        {
            return;
        }
        match serde_json::from_value::<Vec<PendingDelivery>>(e["deliveries"].clone()) {
            Ok(items) => {
                self.deliveries.deleting.retain(|k| items.iter().any(|i| &i.key == k));
                self.deliveries.items = items;
                self.deliveries.loading = false;
                self.deliveries.loaded = true;
                self.deliveries.error.clear();
            }
            Err(err) => {
                self.deliveries.loading = false;
                self.deliveries.error = format!("Could not read pending messages: {err}");
            }
        }
        cx.notify();
    }

    pub(super) fn handle_pending_deliveries_error(
        &mut self,
        id: Id,
        e: &Value,
        cx: &mut Context<Self>,
    ) {
        if !self.deliveries.open || self.deliveries.pane != Some(id) {
            return;
        }
        if let Some(seq) = e["seq"].as_u64()
            && seq != self.deliveries.load_seq
        {
            return;
        }
        self.deliveries.loading = false;
        self.deliveries.error = strval(e, "message");
        if self.deliveries.error.is_empty() {
            self.deliveries.error = "Could not load pending messages.".into();
        }
        cx.notify();
    }

    pub(super) fn handle_pending_delivery_deleted(
        &mut self,
        id: Id,
        e: &Value,
        cx: &mut Context<Self>,
    ) {
        let key = strval(e, "key");
        if self.deliveries.pane == Some(id) {
            self.deliveries.deleting.remove(&key);
            self.deliveries.items.retain(|item| item.key != key);
            self.deliveries.error.clear();
            if self.deliveries.open {
                self.refresh_pending_deliveries(cx);
            }
        }
        self.show_toast(Some(id), "Deleted pending message".into(), false, cx);
        cx.notify();
    }

    pub(super) fn handle_pending_delivery_delete_error(
        &mut self,
        id: Id,
        e: &Value,
        cx: &mut Context<Self>,
    ) {
        let key = strval(e, "key");
        let message = {
            let msg = strval(e, "message");
            if msg.is_empty() {
                "Could not delete the pending message.".into()
            } else {
                msg
            }
        };
        if self.deliveries.pane == Some(id) {
            self.deliveries.deleting.remove(&key);
            self.deliveries.error = message;
            if self.deliveries.open {
                self.refresh_pending_deliveries(cx);
            }
        } else {
            self.show_toast(Some(id), message, false, cx);
        }
        cx.notify();
    }

    fn copy_pending_delivery(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(item) = self.deliveries.items.iter().find(|i| i.key == key) else {
            return;
        };
        let pane_id = self.deliveries.pane;
        cx.write_to_clipboard(ClipboardItem::new_string(item.text.clone()));
        self.show_toast(pane_id, "Copied pending message".into(), false, cx);
    }

    fn delete_pending_delivery(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(id) = self.deliveries.pane else {
            return;
        };
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        if !self.deliveries.deleting.insert(key.to_owned()) {
            return;
        }
        self.deliveries.error.clear();
        pane.read(cx)
            .command("deleteDelivery", json!({ "key": key }));
        cx.notify();
    }

    pub(super) fn pending_deliveries_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.deliveries.open {
            return None;
        }
        let pane_id = self.deliveries.pane?;
        let pane = self.panes.get(&pane_id)?.read(cx);
        let connected = pane.connection == ConnectionState::Connected;
        let reason_label = wait_reason_label(pane.waiting_reason.as_deref());
        let displayed_count = if self.deliveries.loaded {
            self.deliveries.items.len()
        } else {
            pane.waiting as usize
        };

        let header = row()
            .px(px(16.))
            .py(px(12.))
            .gap(px(10.))
            .border_b_1()
            .border_color(rgb(0x252525))
            .child(
                div()
                    .size(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .bg(rgb(0x1e1e1e))
                    .border_1()
                    .border_color(rgb(0x2d2d2d))
                    .child(
                        lucide_icon(LucideIcon::Clock)
                            .size(px(15.))
                            .text_color(rgb(0xf59e0b)),
                    ),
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
                            .gap(px(7.))
                            .child(
                                text("Pending messages", 14., TEXT)
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .when(displayed_count > 0, |el| {
                                el.child(pill(
                                    displayed_count.to_string(),
                                    0xfde68a,
                                    0x28200e,
                                    0x5c4618,
                                ))
                            })
                            .when_some(reason_label, |el, reason| {
                                el.child(pill(reason, MUTED, 0x1b1b1b, 0x2b2b2b))
                            }),
                    )
                    .when(!self.deliveries.title.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .child(self.deliveries.title.clone()),
                        )
                    }),
            )
            .child(
                div()
                    .id("refresh-pending-deliveries")
                    .role(gpui::accesskit::Role::Button)
                    .focusable()
                    .tab_stop(true)
                    .size(px(30.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .items_center()
                    .rounded(px(6.))
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|e| e.bg(rgb(0x202020)).text_color(rgb(TEXT)))
                    .tooltip(|w, cx| Tooltip::text("Refresh pending messages", w, cx))
                    .on_click(cx.listener(|s, _, _, cx| s.refresh_pending_deliveries(cx)))
                    .child(if self.deliveries.loading {
                        Icon::new(LucideIcon::RefreshCw)
                            .size(IconSize::Sm)
                            .color(rgb(MUTED))
                            .spin()
                            .into_any_element()
                    } else {
                        lucide_icon(LucideIcon::RefreshCw)
                            .size(px(14.5))
                            .into_any_element()
                    }),
            )
            .child(icon(
                "close-pending-deliveries",
                LucideIcon::X,
                cx,
                |s, w, cx| {
                    s.close_pending_deliveries(w, cx);
                },
            ));

        let error_banner = (!self.deliveries.error.is_empty()).then(|| {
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
                        .flex_none()
                        .text_color(rgb(0xf87171)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(rgb(0xfecaca))
                        .child(self.deliveries.error.clone()),
                )
                .child(
                    Button::new("pending-deliveries-retry")
                        .secondary()
                        .size(ComponentSize::Xs)
                        .label("Retry")
                        .on_click(cx.listener(|s, _, _, cx| s.refresh_pending_deliveries(cx))),
                )
        });

        let body = if self.deliveries.loading && !self.deliveries.loaded {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(text("Loading pending messages…", 13., MUTED))
                .into_any_element()
        } else if self.deliveries.items.is_empty() {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .px(px(24.))
                .gap(px(8.))
                .child(
                    div()
                        .size(px(36.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(999.))
                        .bg(rgb(0x1b1b1b))
                        .border_1()
                        .border_color(rgb(0x292929))
                        .child(
                            lucide_icon(LucideIcon::Clock)
                                .size(px(17.))
                                .text_color(rgb(MUTED)),
                        ),
                )
                .child(
                    text("No pending messages", 13.5, TEXT)
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .text_center()
                        .child("Queued messages waiting to be typed into this session appear here."),
                )
                .into_any_element()
        } else {
            let order_hint = if self.deliveries.items.len() == 1 {
                "Next message to be delivered"
            } else {
                "Sorted from most imminent (next) to least"
            };
            let cards: Vec<AnyElement> = self
                .deliveries
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let is_next = index == 0;
                    let deleting = self.deliveries.deleting.contains(&item.key);
                    let copy_key = item.key.clone();
                    let delete_key = item.key.clone();
                    let char_count = item.text.chars().count();
                    let char_label = if char_count == 1 {
                        "1 char".to_owned()
                    } else {
                        format!("{} chars", format_thousands(char_count))
                    };
                    let order_pill = if is_next && item.forced {
                        pill("#1 · Delivering next", 0xfde68a, 0x28200e, 0x5c4618)
                    } else if is_next {
                        pill("#1 · Next", TEXT, 0x262626, 0x3b3b3b)
                    } else {
                        pill(format!("#{}", index + 1), MUTED, 0x141414, 0x292929)
                    };

                    col()
                        .id(("pending-delivery-card", index))
                        .w_full()
                        .rounded(px(10.))
                        .bg(rgb(0x181818))
                        .border_1()
                        .border_color(rgb(if is_next { 0x343434 } else { 0x262626 }))
                        .overflow_hidden()
                        .child(
                            row()
                                .w_full()
                                .px(px(12.))
                                .py(px(8.))
                                .bg(rgb(0x1b1b1b))
                                .border_b_1()
                                .border_color(rgb(0x242424))
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    row()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(8.))
                                        .child(order_pill)
                                        .child(text(char_label, 11., MUTED)),
                                )
                                .child(
                                    row()
                                        .flex_none()
                                        .gap(px(6.))
                                        .child(
                                            Button::new(("pending-delivery-copy", index))
                                                .secondary()
                                                .size(ComponentSize::Xs)
                                                .leading_icon(LucideIcon::Copy)
                                                .label("Copy")
                                                .tooltip_text("Copy pending message")
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    s.copy_pending_delivery(&copy_key, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new(("pending-delivery-delete", index))
                                                .outline()
                                                .size(ComponentSize::Xs)
                                                .leading_icon(LucideIcon::Trash)
                                                .label(if deleting { "Deleting…" } else { "Delete" })
                                                .text_color(rgb(0xf87171))
                                                .disabled(deleting || !connected)
                                                .tooltip_text("Delete pending message")
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    s.delete_pending_delivery(&delete_key, cx);
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            div().w_full().p(px(10.)).child(
                                div()
                                    .id(("pending-delivery-body", index))
                                    .w_full()
                                    .max_h(px(240.))
                                    .overflow_y_scroll()
                                    .px(px(10.))
                                    .py(px(8.))
                                    .rounded(px(6.))
                                    .bg(rgb(0x0d0d0d))
                                    .border_1()
                                    .border_color(rgb(0x232323))
                                    .font_family(crate::terminal::FAMILY)
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .text_color(rgb(0xdcdce0))
                                    .child(item.text.clone()),
                            ),
                        )
                        .into_any_element()
                })
                .collect();

            col()
                .id("pending-deliveries-scroll")
                .flex_1()
                .overflow_y_scroll()
                .track_scroll(&self.deliveries.scroll)
                .px(px(16.))
                .py(px(14.))
                .gap(px(10.))
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .gap(px(8.))
                        .child(text(order_hint, 11.5, MUTED))
                        .child(
                            Button::new("pending-deliveries-deliver-next")
                                .secondary()
                                .size(ComponentSize::Xs)
                                .leading_icon(LucideIcon::CornerDownLeft)
                                .label("Deliver next")
                                .disabled(!connected)
                                .tooltip_text("Deliver the next waiting message now")
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(p) = s.panes.get(&pane_id) {
                                        p.read(cx).command("deliver", json!({}));
                                    }
                                    s.refresh_pending_deliveries(cx);
                                })),
                        ),
                )
                .children(cards)
                .into_any_element()
        };

        Some(
            div()
                .id("pending-deliveries-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x0000005c))
                .flex()
                .flex_row()
                .justify_end()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| s.close_pending_deliveries(w, cx)),
                )
                .child(
                    col()
                        .id("pending-deliveries-drawer")
                        .track_focus(&self.deliveries.focus)
                        .w(px(560.))
                        .max_w(relative(0.92))
                        .h_full()
                        .bg(rgb(0x131313))
                        .border_l_1()
                        .border_color(rgb(0x282828))
                        .shadow_lg()
                        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                        .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                            if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                                s.close_pending_deliveries(w, cx);
                                w.prevent_default();
                                cx.stop_propagation();
                            }
                        }))
                        .child(header)
                        .children(error_banner)
                        .child(body),
                )
                .into_any_element(),
        )
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod ui_test {
    use super::*;
    use crate::prefs::{Preferences, ShellProfile};
    use std::path::PathBuf;

    #[core::prelude::v1::test]
    fn pending_deliveries_drawer_lists_copies_deletes_and_syncs() -> anyhow::Result<()> {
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
        let window = test.open_window(size(px(1180.), px(760.)), |w, cx| {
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

        // Open a managed pane with 3 waiting messages.
        let pane_id = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "opened",
                        "pane": 1,
                        "window": s.id,
                        "title": "codex-ops · Ubuntu (WSL)",
                        "tool": "codex",
                        "server": "http://127.0.0.1:6620",
                        "sessionKey": "http://127.0.0.1:6620\0t1\0s1"
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "connection",
                        "pane": 1,
                        "state": { "kind": "connected" }
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "deliveries",
                        "pane": 1,
                        "waiting": 3,
                        "reason": "busy"
                    }),
                    w,
                    cx,
                );
                s.remote[&1]
            })
        })?;
        while commands.try_recv().is_ok() {}
        render(&mut test)?;
        if let Some(path) = std::env::var_os("OUTPOST_PENDING_BANNER_SCREENSHOT") {
            let path = PathBuf::from(path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            test.capture_screenshot(window.into())?.save(&path)?;
        }

        // Open Pending Messages drawer.
        let seq = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.open_pending_deliveries(pane_id, w, cx);
                assert!(s.deliveries.open);
                assert_eq!(s.deliveries.pane, Some(pane_id));
                assert!(s.deliveries.loading);
                s.deliveries.load_seq
            })
        })?;
        let mut requested_list = false;
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "deliveries" && cmd["pane"] == 1 && cmd["seq"] == seq {
                requested_list = true;
            }
        }
        assert!(requested_list, "opening drawer must request pending deliveries");

        // Feed ordered pending deliveries (most imminent first).
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                // Stale seq must be ignored.
                s.event(
                    json!({
                        "event": "pendingDeliveries",
                        "pane": 1,
                        "seq": seq + 99,
                        "deliveries": []
                    }),
                    w,
                    cx,
                );
                assert!(s.deliveries.loading);

                s.event(
                    json!({
                        "event": "pendingDeliveries",
                        "pane": 1,
                        "seq": seq,
                        "deliveries": [
                            {
                                "key": "msg_1",
                                "text": "[Outpost: Scheduled · Verify recovery]\nCheck status.py and report remaining rows.",
                                "forced": true
                            },
                            {
                                "key": "msg_2",
                                "text": "[Outpost: From session release-bot]\nOnce tests pass, confirm whether 1.1.9 tag is ready.",
                                "forced": false
                            },
                            {
                                "key": "msg_3",
                                "text": "Summarize all remaining open PRs before end of day.",
                                "forced": false
                            }
                        ]
                    }),
                    w,
                    cx,
                );
                assert!(!s.deliveries.loading);
                assert!(s.deliveries.loaded);
                assert_eq!(s.deliveries.items.len(), 3);
                assert_eq!(s.deliveries.items[0].key, "msg_1");
                assert_eq!(s.deliveries.items[1].key, "msg_2");
                assert_eq!(s.deliveries.items[2].key, "msg_3");
            });
        })?;
        render(&mut test)?;

        if let Some(path) = std::env::var_os("OUTPOST_PENDING_DELIVERIES_SCREENSHOT") {
            let path = PathBuf::from(path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            test.capture_screenshot(window.into())?.save(&path)?;
        }

        // Copy second entry to clipboard.
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.copy_pending_delivery("msg_2", cx);
                let clip = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                assert_eq!(
                    clip,
                    "[Outpost: From session release-bot]\nOnce tests pass, confirm whether 1.1.9 tag is ready."
                );
                assert_eq!(
                    s.toast.as_ref().map(|t| t.message.as_str()),
                    Some("Copied pending message")
                );
            });
        })?;

        // Delete second entry; verify command and list update.
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.delete_pending_delivery("msg_2", cx);
                assert!(s.deliveries.deleting.contains("msg_2"));
            });
        })?;
        let mut requested_delete = false;
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "deleteDelivery" && cmd["pane"] == 1 && cmd["key"] == "msg_2" {
                requested_delete = true;
            }
        }
        assert!(requested_delete, "deleting must dispatch deleteDelivery");

        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "pendingDeliveryDeleted",
                        "pane": 1,
                        "key": "msg_2"
                    }),
                    w,
                    cx,
                );
                assert!(!s.deliveries.deleting.contains("msg_2"));
                assert_eq!(
                    s.deliveries
                        .items
                        .iter()
                        .map(|i| i.key.as_str())
                        .collect::<Vec<_>>(),
                    vec!["msg_1", "msg_3"]
                );
            });
        })?;

        // When waiting count drops to 0, drawer immediately clears without leaving stale items.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "deliveries",
                        "pane": 1,
                        "waiting": 0,
                        "reason": null
                    }),
                    w,
                    cx,
                );
                assert!(s.deliveries.items.is_empty());
                assert!(!s.deliveries.loading);
            });
        })?;

        // Escape closes the drawer and restores terminal focus.
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
        })?;
        render(&mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(!s.deliveries.open);
            assert!(s.deliveries.pane.is_none());
            assert!(
                s.panes[&pane_id].read(cx).focus.is_focused(w),
                "closing Pending Messages drawer must restore terminal focus"
            );
            w.remove_window();
        })?;
        test.run_until_parked();
        Ok(())
    }

    #[core::prelude::v1::test]
    fn switching_sessions_closes_open_drawers_and_flushes_todo() -> anyhow::Result<()> {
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
        let window = test.open_window(size(px(1180.), px(760.)), |w, cx| {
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
            Ok(())
        };

        // Open two managed session tabs (pane A and pane B).
        let (pane_a, pane_b) = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "opened",
                        "pane": 1,
                        "window": s.id,
                        "title": "session-a · Ubuntu",
                        "tool": "codex",
                        "server": "http://127.0.0.1:6620",
                        "sessionKey": "http://127.0.0.1:6620\0t1\0s1"
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "opened",
                        "pane": 2,
                        "window": s.id,
                        "title": "session-b · Ubuntu",
                        "tool": "claude",
                        "server": "http://127.0.0.1:6620",
                        "sessionKey": "http://127.0.0.1:6620\0t1\0s2"
                    }),
                    w,
                    cx,
                );
                let a = s.remote[&1];
                let b = s.remote[&2];
                s.select(a, w, cx);
                (a, b)
            })
        })?;
        render(&mut test)?;

        // 1. Open Session Info on A, re-selecting A keeps it open and focused; switching to B closes it and focuses B.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.open_session_info(pane_a, w, cx);
                s.info.reveal_secrets = true;
                s.select(pane_a, w, cx);
                assert!(s.info.open, "re-selecting the same pane must keep Session Info open");
                assert!(
                    !s.panes[&pane_a].read(cx).focus.is_focused(w),
                    "re-selecting the same pane must not steal focus from the open drawer"
                );
                s.select(pane_b, w, cx);
                assert!(!s.info.open, "switching sessions must close Session Info");
                assert!(s.info.pane.is_none());
                assert!(!s.info.reveal_secrets);
                assert!(
                    s.panes[&pane_b].read(cx).focus.is_focused(w),
                    "switching sessions must focus the newly selected terminal"
                );
            });
        })?;

        // 2. Open Session TODO on B with unsaved edits; switching to A flushes edits, closes TODO, and focuses A.
        let todo_seq = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.open_session_todo(pane_b, w, cx);
                s.todo.load_seq
            })
        })?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "sessionTodo",
                        "pane": 2,
                        "seq": todo_seq,
                        "scratchpad": "",
                        "prompts": [],
                        "updatedAt": null
                    }),
                    w,
                    cx,
                );
                s.todo.scratchpad.update(cx, |input, cx| {
                    input.set_value("Unsaved note before tab switch", cx);
                });
            });
        })?;
        while commands.try_recv().is_ok() {}
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.select(pane_a, w, cx);
                assert!(!s.todo.open, "switching sessions must close Session TODO");
                assert!(s.todo.pane.is_none());
                assert!(
                    s.panes[&pane_a].read(cx).focus.is_focused(w),
                    "switching sessions must focus pane A after closing TODO"
                );
            });
        })?;
        let mut flushed_b = false;
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "saveSessionTodo"
                && cmd["pane"] == 2
                && cmd["input"]["scratchpad"] == "Unsaved note before tab switch"
            {
                flushed_b = true;
            }
        }
        assert!(flushed_b, "closing Session TODO on session switch must flush unsaved edits");

        // 3. Open Pending messages on A; switching to B closes it and focuses B.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.open_pending_deliveries(pane_a, w, cx);
                assert!(s.deliveries.open);
                s.select(pane_b, w, cx);
                assert!(!s.deliveries.open, "switching sessions must close Pending messages");
                assert!(s.deliveries.pane.is_none());
                assert!(s.panes[&pane_b].read(cx).focus.is_focused(w));
                w.remove_window();
            });
        })?;
        test.run_until_parked();
        Ok(())
    }
}

//! Navigation and viewport controls shared by both phone launchers.
use super::*;

pub(super) const TOOLBAR_HEIGHT: f32 = 62.;

impl Phone {
    pub(super) fn button(
        &self,
        id: &'static str,
        icon: LucideIcon,
        label: &'static str,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.icon_button(id, lucide_icon(icon), label, action, cx)
    }

    pub(super) fn icon_button(
        &self,
        id: &'static str,
        icon: gpui::icons::Icon,
        label: &'static str,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .flex()
            .items_center()
            .justify_center()
            .size(px(44.))
            .flex_shrink_0()
            .rounded(px(10.))
            .cursor_pointer()
            .active(|s| s.bg(rgb(BORDER)))
            .on_click(cx.listener(move |s, _, w, cx| action(s, w, cx)))
            .child(icon.size(px(20.)).color(rgb(TEXT)))
    }

    pub(super) fn header(
        &self,
        width: Pixels,
        connection: &Status,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let preview = self.page == Page::Preview;
        let narrow = width < px(365.);
        let short = preview && narrow;
        let title = self
            .selected
            .as_ref()
            .map(|v| super::sessions::session_title(v).to_owned())
            .unwrap_or_else(|| if short { "Preview" } else { "Terminal" }.into());
        let activity = self
            .live
            .as_ref()
            .and_then(|live| live.activity)
            .map(super::sessions::activity_label);
        let status = match connection {
            _ if preview => "Offline preview",
            Status::Online => activity.as_deref().unwrap_or("Connected"),
            Status::Connecting => "Connecting…",
            Status::Reconnecting(_) => "Reconnecting…",
            Status::Closed(_) => "Disconnected",
            Status::Stopped => "Stopped",
            Status::UpdateRequired => "Update required",
        };
        let subtitle =
            if let Some(machine) = self.selected.as_ref().and_then(|v| v.machine.as_ref()) {
                format!("{status}  ·  {machine}")
            } else {
                status.to_owned()
            };
        div()
            .flex()
            .items_center()
            .h(px(62.))
            .flex_shrink_0()
            .pl(px(4.))
            .pr(px(if narrow { 6. } else { 10. }))
            .gap(px(if narrow { 0. } else { 3. }))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(if self.parent.is_some() {
                self.button(
                    "close-split",
                    LucideIcon::X,
                    "Close split view",
                    Self::back,
                    cx,
                )
            } else {
                self.button("back", LucideIcon::ChevronLeft, "Go back", Self::back, cx)
            })
            .child(
                div()
                    .id("terminal-title")
                    .when(!preview && self.parent.is_none(), |d| {
                        d.role(Role::Button)
                            .aria_label(format!("Switch session, {title}, {subtitle}"))
                            .on_click(cx.listener(|s, _, w, cx| s.switch_session(w, cx)))
                    })
                    .flex()
                    .flex_col()
                    .justify_center()
                    .h(px(48.))
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(if narrow { 16. } else { 17. }))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(WHITE))
                                    .child(title),
                            )
                            .when(!preview && self.parent.is_none(), |d| {
                                d.child(
                                    lucide_icon(LucideIcon::ChevronDown)
                                        .size(px(15.))
                                        .flex_shrink_0()
                                        .color(rgb(MUTED)),
                                )
                            }),
                    )
                    .when(!short, |s| {
                        s.child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .child(subtitle),
                        )
                    }),
            )
            .when(self.screen.ready, |s| {
                s.child(self.button(
                    "find",
                    LucideIcon::Search,
                    "Find in terminal",
                    |s, w, cx| s.toggle_tool(Tool::Find, w, cx),
                    cx,
                ))
                .child(
                    self.button(
                        "select",
                        LucideIcon::Copy,
                        "Select and copy",
                        |s, w, cx| s.toggle_tool(Tool::Select, w, cx),
                        cx,
                    )
                    .when(self.tool == Tool::Select, |d| {
                        d.rounded_full().bg(rgb(STROKE))
                    }),
                )
            })
            .when(preview, |s| s.child(self.width_switch(cx)))
            .when(!preview && self.parent.is_none(), |s| {
                s.child(
                    self.button(
                        "session-menu",
                        LucideIcon::Ellipsis,
                        "Session actions",
                        Self::open_menu,
                        cx,
                    )
                    .rounded_full()
                    .bg(rgb(BORDER))
                    .relative()
                    .when(self.files.changed, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(2.))
                                .right(px(2.))
                                .size(px(9.))
                                .rounded_full()
                                .bg(rgb(WHITE)),
                        )
                    })
                    .active(|s| s.bg(rgb(STROKE))),
                )
            })
    }

    fn width_switch(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut switch = div()
            .flex()
            .items_center()
            .rounded(px(12.))
            .bg(rgb(BORDER))
            .px(px(3.));
        for example in [Example::Compact, Example::Desktop] {
            let label = example.cols().to_string();
            let chosen = self.example == example;
            switch = switch.child(
                div()
                    .id(("columns", usize::from(example.cols())))
                    .aria_label(format!("{label} columns"))
                    .aria_selected(chosen)
                    .w(px(46.))
                    .h(px(44.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .size_full()
                            .h(px(36.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(9.))
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if chosen { BLACK } else { MUTED }))
                            .when(chosen, |s| s.bg(rgb(TEXT)))
                            .child(label),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if s.example != example {
                            s.set_tool(Tool::None, w, cx);
                            s.example = example;
                            s.reset_view();
                            s.restart(cx);
                        }
                    })),
            );
        }
        switch
    }

    /// Keep the terminal mounted underneath so a new attachment can measure
    /// its grid immediately and a reconnect never resizes the running tool.
    pub(super) fn connection_overlay(
        &self,
        status: Status,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let pending = matches!(status, Status::Connecting | Status::Reconnecting(_));
        let stopped = status == Status::Stopped;
        let (title, detail, action) = match status {
            Status::Connecting => ("Connecting…", String::new(), None),
            Status::Reconnecting(attempt) => (
                "Reconnecting…",
                format!("Retrying automatically · Attempt {attempt}"),
                Some("Retry now"),
            ),
            Status::Stopped => (
                "Session stopped",
                "Restart the coding tool to continue.".into(),
                Some("Restart"),
            ),
            Status::Closed(reason) => ("Disconnected", reason, Some("Reconnect")),
            Status::UpdateRequired => (
                "Server update needed",
                format!(
                    "Update the server and machine to Outpost {}.",
                    outpost_protocol::WORKSPACE_VERSION
                ),
                Some("Try again"),
            ),
            Status::Online => return None,
        };
        let icon = if pending {
            lucide_icon(LucideIcon::LoaderCircle)
                .color(rgb(TEXT))
                .spin()
        } else if stopped {
            lucide_icon(LucideIcon::CircleStop).color(rgb(MUTED))
        } else {
            lucide_icon(LucideIcon::WifiOff).color(rgb(0xf87171))
        };
        let card = div()
            .id("terminal-status")
            .occlude()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(if compact { 9. } else { 16. }))
            .max_w(px(342.))
            .min_w_0()
            .p(px(if compact { 10. } else { 20. }))
            .rounded(px(20.))
            .border_1()
            .border_color(rgb(STROKE))
            .bg(rgba(0x1b1b1df7))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(icon.size(px(20.)))
                    .child(title),
            )
            .when(!compact && !detail.is_empty(), |d| {
                d.child(
                    div()
                        .id("disconnect-detail")
                        .max_h(px(84.))
                        .overflow_y_scroll()
                        .text_center()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .text_color(rgb(MUTED))
                        .child(detail),
                )
            })
            .when_some(action, |d, label| {
                d.w_full().child(
                    div()
                        .flex()
                        .w_full()
                        .gap(px(10.))
                        .child(
                            controls::action("close-terminal", "Close", true)
                                .flex_1()
                                .h(px(44.))
                                .bg(rgb(STROKE))
                                .text_color(rgb(TEXT))
                                .active(|d| d.bg(rgb(BORDER)))
                                .on_click(cx.listener(|s, _, w, cx| s.back(w, cx))),
                        )
                        .child(
                            controls::action("recover-terminal", label, true)
                                .flex_1()
                                .h(px(44.))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if stopped {
                                        s.attach(StartPolicy::StartIfStopped, cx);
                                    } else {
                                        s.reconnect(cx);
                                    }
                                })),
                        ),
                )
            });
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.))
                .bg(rgba(0x00000066))
                .child(card),
        )
    }

    pub(super) fn toolbar(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.page == Page::Preview;
        let viewer = &self.screen.viewer;
        let dims = format!("{}×{}", viewer.columns(), viewer.rows());
        let reading_history = !self.viewport.at_live_end();
        div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(10.))
            .h(px(TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .on_scroll(cx.listener(|s, e: &ScrollEvent, w, cx| s.recent_swipe(e, w, cx)))
            .when(preview, |s| {
                s.child(self.button(
                    "restart",
                    LucideIcon::RotateCcw,
                    "Replay output",
                    |s, w, cx| {
                        s.set_tool(Tool::None, w, cx);
                        s.restart(cx)
                    },
                    cx,
                ))
            })
            .when(!preview, |s| {
                s.child(
                    self.button(
                        "bottom",
                        LucideIcon::ArrowDownToLine,
                        "Jump to latest output",
                        |s, _, cx| {
                            s.viewport = Viewport::default();
                            if let Some(live) = &s.live {
                                live.observe();
                            }
                            cx.notify();
                        },
                        cx,
                    )
                    .rounded_full()
                    .when(reading_history, |d| d.bg(rgb(0x414141)))
                    .when(!reading_history, |d| d.opacity(0.55)),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .rounded(px(14.))
                    .bg(rgb(SURFACE))
                    .child(
                        self.button(
                            "minus",
                            LucideIcon::Minus,
                            "Zoom out",
                            |s, _, cx| {
                                s.zoom.adjust(-1.);
                                cx.notify()
                            },
                            cx,
                        )
                        .when(!self.zoom.is_zoomed(), |d| d.opacity(0.5)),
                    )
                    .child(
                        div()
                            .id("fit")
                            .role(Role::Button)
                            .aria_label(format!("{dims}, fit entire terminal"))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .h(px(44.))
                            .min_w(px(62.))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.reset_view();
                                cx.notify()
                            }))
                            .font_family(FAMILY)
                            .text_size(px(13.))
                            .text_color(rgb(TEXT))
                            .active(|d| d.bg(rgb(BORDER)))
                            .child(dims),
                    )
                    .child(self.button(
                        "plus",
                        LucideIcon::Plus,
                        "Zoom in",
                        |s, _, cx| {
                            s.zoom.adjust(1.);
                            cx.notify()
                        },
                        cx,
                    )),
            )
            .when(self.can_type(), |s| {
                s.child(self.button(
                    "keyboard",
                    LucideIcon::Keyboard,
                    "Show terminal keyboard",
                    |s, w, cx| s.set_tool(Tool::Keys, w, cx),
                    cx,
                ))
            })
            .child(self.compose_button(width < px(if preview { 340. } else { 374. }), cx))
    }
}

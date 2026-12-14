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
        div()
            .id(id)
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
            .child(lucide_icon(icon).size(px(20.)).color(rgb(TEXT)))
    }

    pub(super) fn header(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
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
        let status = match self.live.as_ref().map(|l| l.status) {
            Some(Status::Online) => activity.as_deref().unwrap_or("Connected"),
            Some(Status::Closed) => "Disconnected",
            Some(Status::Stopped) => "Stopped",
            Some(Status::UpdateRequired) => "Disconnected",
            Some(Status::Reconnecting) => "Reconnecting…",
            _ if preview => "Offline preview",
            _ if self.job.is_none() => "Disconnected",
            _ => "Connecting…",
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
            .child(self.button("back", LucideIcon::ChevronLeft, "Go back", Self::back, cx))
            .child(
                div()
                    .id("terminal-title")
                    .when(!preview, |d| {
                        d.aria_label("Switch session")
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
                            .when(!preview, |d| {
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
            .when(!preview, |s| {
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

    pub(super) fn connection_action(
        &self,
        status: Status,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let update = status == Status::UpdateRequired;
        let (title, detail, label, id, icon) = if update {
            let server = self
                .account
                .as_ref()
                .map(|a| a.server())
                .unwrap_or("this server");
            let host = server
                .strip_prefix("https://")
                .or_else(|| server.strip_prefix("http://"))
                .unwrap_or(server);
            (
                "Server update needed",
                format!(
                    "Update Outpost on {host} and the machine to {} (terminal protocol {}). Your terminal size hasn’t changed.",
                    outpost_protocol::WORKSPACE_VERSION,
                    outpost_protocol::terminal::TERMINAL_PROTOCOL_VERSION
                ),
                "Try again",
                "retry-server",
                LucideIcon::RefreshCw,
            )
        } else {
            (
                "Session stopped",
                "Start the tool to continue this conversation.".to_owned(),
                "Start session",
                "start-session",
                LucideIcon::Play,
            )
        };
        div()
            .flex()
            .flex_col()
            .max_w(px(356.))
            .min_w_0()
            .items_center()
            .gap(px(14.))
            .p(px(14.))
            .flex_shrink_0()
            .when(!self.screen.ready || update, |s| {
                s.child(
                    lucide_icon(LucideIcon::SquareTerminal)
                        .size(px(36.))
                        .color(rgb(MUTED)),
                )
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(rgb(MUTED))
                        .text_center()
                        .child(detail),
                )
            })
            .child(
                div()
                    .id(id)
                    .aria_label(label)
                    .h(px(48.))
                    .px(px(22.))
                    .mt(px(if self.screen.ready { 0. } else { 8. }))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(14.))
                    .bg(rgb(TEXT))
                    .text_color(rgb(BLACK))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .active(|s| s.bg(rgb(MUTED)))
                    .child(lucide_icon(icon).size(px(16.)).color(rgb(BLACK)))
                    .child(label)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if update {
                            s.reconnect(cx);
                        } else if let Some(live) = &mut s.live {
                            live.reconnect(StartPolicy::StartIfStopped);
                            cx.notify();
                        }
                    })),
            )
    }

    pub(super) fn toolbar(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.page == Page::Preview;
        let viewer = &self.screen.viewer;
        let dims = format!("{}×{}", viewer.columns(), viewer.rows());
        div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(10.))
            .h(px(TOOLBAR_HEIGHT))
            .flex_shrink_0()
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
                s.child(self.button(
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
                ))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .rounded(px(14.))
                    .bg(rgb(SURFACE))
                    .child(self.button(
                        "minus",
                        LucideIcon::Minus,
                        "Zoom out",
                        |s, _, cx| {
                            s.zoom.adjust(-1.);
                            cx.notify()
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .id("fit")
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
            .when(self.tool == Tool::Keys, |s| {
                s.child(self.button(
                    "close-keys",
                    LucideIcon::X,
                    "Close terminal keys",
                    |s, w, cx| s.set_tool(Tool::None, w, cx),
                    cx,
                ))
            })
            .when(self.tool != Tool::Keys && self.can_type(), |s| {
                s.child(self.button(
                    "keyboard",
                    LucideIcon::Keyboard,
                    "Type in terminal",
                    |s, w, cx| s.type_here(w, cx),
                    cx,
                ))
            })
            .child(self.compose_button(width < px(if preview { 340. } else { 374. }), cx))
    }
}

//! The remote session keeps receiving output while its controls are open.
//! Only the terminal page takes sizing control of the shared PTY.
use super::{controls::*, *};
use outpost_client::session::RemoteSession;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Confirm {
    Stop,
    Restart,
    Clear,
    DiscardNotes,
}

impl Phone {
    pub(super) fn remote_session(&self) -> Option<(Arc<Account>, RemoteSession)> {
        let account = self.account.clone()?;
        let remote = account.remote(&self.selected.as_ref()?.session).ok()?;
        Some((account, remote))
    }

    pub(super) fn open_menu(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() || self.selected.is_none() {
            return;
        }
        self.set_tool(Tool::None, w, cx);
        if let Some(live) = &mut self.live {
            live.blur();
        }
        self.alerts.clear_banners();
        self.page = Page::Menu;
        cx.notify();
    }

    pub(super) fn close_panel(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.files.transferring()
            || (self.job.is_some() && matches!(self.page, Page::Confirm(_)))
            || (self.job.is_some() && self.todo.is_some())
        {
            return;
        }
        if self.page == Page::Files && self.files.back() {
            cx.notify();
            return;
        }
        self.dismiss_keyboard(w, cx);
        self.job = None;
        self.notice = None;
        if self.page == Page::Todo && self.todo.as_ref().is_some_and(|t| t.changed(cx)) {
            self.page = Page::Confirm(Confirm::DiscardNotes);
        } else {
            self.page = self.panel_parent();
            if self.page == Page::Menu {
                self.todo = None;
            }
        }
        cx.notify();
    }

    pub(super) fn session_menu(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected.as_ref().expect("session menu");
        let attached = self.live.as_ref().is_some_and(Live::can_send);
        let body = div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .mt(px(22.))
                    .mb(px(4.))
                    .child(super::sessions::agent_tile(selected, false))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(WHITE))
                                    .text_size(px(19.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(super::sessions::session_title(selected).to_owned()),
                            )
                            .when_some(selected.machine.clone(), |d, machine| {
                                d.child(
                                    div()
                                        .truncate()
                                        .text_size(px(14.))
                                        .text_color(rgb(MUTED))
                                        .child(machine),
                                )
                            }),
                    ),
            )
            .child(
                mobile::grouped_list()
                    .title("Session")
                    .child(
                        row(
                            "switch-session",
                            LucideIcon::ArrowRightLeft,
                            "Switch session",
                        )
                        .child(chevron())
                        .on_click(cx.listener(|s, _, w, cx| s.switch_session(w, cx))),
                    )
                    .when(
                        width >= px(split::MIN_WIDTH) && self.second.is_none(),
                        |d| {
                            d.child(
                                row("open-split", LucideIcon::Columns2, "Open in split view")
                                    .child(chevron())
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.switch_session(w, cx);
                                        s.page = Page::Split;
                                    })),
                            )
                        },
                    )
                    .child(
                        row("notes", LucideIcon::ListTodo, "Session TODO")
                            .when(selected.pending_prompts > 0, |s| {
                                s.child(count_badge(selected.pending_prompts as usize, false))
                            })
                            .child(chevron())
                            .on_click(cx.listener(|s, _, w, cx| s.open_notes(w, cx))),
                    )
                    .when(attached, |d| {
                        d.child(
                            row(
                                "files",
                                LucideIcon::FolderOpen,
                                if self.files.changed {
                                    "Session files · Updated"
                                } else {
                                    "Session files"
                                },
                            )
                            .child(chevron())
                            .on_click(cx.listener(|s, _, _, cx| s.open_files(cx))),
                        )
                    })
                    .child(
                        row("edit-session", LucideIcon::Settings2, "Edit session")
                            .child(chevron())
                            .on_click(cx.listener(|s, _, w, cx| s.edit_session(false, w, cx))),
                    )
                    .child(
                        row("fork-session", LucideIcon::GitFork, "Fork session")
                            .child(chevron())
                            .on_click(cx.listener(|s, _, w, cx| s.edit_session(true, w, cx))),
                    ),
            )
            .child(
                mobile::grouped_list()
                    .title("Terminal")
                    .child(
                        row(
                            "terminal-settings",
                            LucideIcon::Settings2,
                            "Terminal preferences",
                        )
                        .child(chevron())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.page = Page::Preferences;
                            cx.notify();
                        })),
                    )
                    .child(
                        row("reconnect", LucideIcon::RefreshCw, "Reconnect").on_click(cx.listener(
                            |s, _, w, cx| {
                                s.close_panel(w, cx);
                                s.reconnect(cx);
                            },
                        )),
                    )
                    .when(attached, |d| {
                        d.child(
                            row("clear-terminal", LucideIcon::Eraser, "Clear terminal").on_click(
                                cx.listener(|s, _, _, cx| {
                                    s.page = Page::Confirm(Confirm::Clear);
                                    cx.notify();
                                }),
                            ),
                        )
                    })
                    .when(
                        self.live
                            .as_ref()
                            .is_some_and(|l| !l.submitting && l.status != Status::Stopped),
                        |d| {
                            d.child(
                                row("restart-agent", LucideIcon::RotateCw, "Restart coding tool")
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.page = Page::Confirm(Confirm::Restart);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                row("stop-agent", LucideIcon::Square, "Stop coding tool").on_click(
                                    cx.listener(|s, _, _, cx| {
                                        s.page = Page::Confirm(Confirm::Stop);
                                        cx.notify();
                                    }),
                                ),
                            )
                        },
                    ),
            );
        self.panel("Session actions", cx)
            .child(scroll("menu", body))
    }

    pub(super) fn confirmation(&self, what: Confirm, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, text, button) = match what {
            Confirm::Restart => (
                "Restart coding tool?",
                "This interrupts any current turn and disconnects other viewers. Outpost starts the remote session with its saved settings.",
                "Restart now",
            ),
            Confirm::Stop => (
                "Stop coding tool?",
                "This ends the remote process, interrupts any current turn and disconnects every viewer. The saved conversation is kept.",
                "Stop coding tool",
            ),
            Confirm::Clear => (
                "Clear terminal?",
                "This clears the shared terminal screen and scrollback for everyone viewing this session.",
                "Clear terminal",
            ),
            Confirm::DiscardNotes => (
                "Discard changes?",
                "Your changes to the scratch pad and pending prompts haven’t been saved.",
                "Discard changes",
            ),
        };
        let enabled = self.job.is_none();
        self.panel(title, cx).child(scroll(
            "confirm-panel",
            div()
                .pt(px(14.))
                .child(section(
                    self.selected
                        .as_ref()
                        .map(|c| c.title.clone())
                        .unwrap_or_default(),
                ))
                .child(div().line_height(px(23.)).child(text))
                .child(
                    action(
                        "confirm",
                        if enabled { button } else { "Stopping…" },
                        enabled,
                    )
                    .mt(px(24.))
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |s, _, _, cx| s.confirm(what, cx)))
                    }),
                )
                .child(
                    div()
                        .id("cancel")
                        .h(px(52.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child("Cancel")
                        .when(enabled, |d| {
                            d.on_click(cx.listener(|s, _, w, cx| s.close_panel(w, cx)))
                        }),
                ),
        ))
    }
    fn confirm(&mut self, what: Confirm, cx: &mut Context<Self>) {
        match what {
            Confirm::Clear => {
                if let Some(live) = &self.live {
                    live.clear_screen();
                }
                self.page = Page::Terminal;
            }
            Confirm::DiscardNotes => {
                self.todo = None;
                self.page = Page::Menu;
            }
            Confirm::Stop | Confirm::Restart => {
                let Some((account, remote)) = self.remote_session() else {
                    return;
                };
                self.run(
                    async move { account.request(remote.terminate()).await },
                    move |s, _, cx| {
                        s.page = Page::Terminal;
                        // Termination is confirmed by HTTP. A fresh attachment avoids
                        // racing the previous socket's end-of-session event.
                        s.stream = None;
                        s.live = None;
                        s.images.clear();
                        s.files = Default::default();
                        s.waiting = None;
                        s.link = None;
                        if what == Confirm::Restart {
                            s.screen = Screen::default();
                            s.screen.set_history(s.preferences.history);
                            s.reset_view();
                            s.attach(StartPolicy::StartIfStopped, cx);
                        } else {
                            s.reconnect(cx);
                        }
                    },
                    cx,
                );
            }
        }
        cx.notify();
    }
}

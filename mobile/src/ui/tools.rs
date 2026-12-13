//! Explicit terminal actions. Reading, searching and composing never emit keystrokes.
use super::*;
use gpui::components::{InputEvent, input};
use outpost_terminal_view::keys;

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Tool {
    None,
    Compose,
    Find,
    Select,
    Keys,
}

impl Phone {
    pub(super) fn toggle_tool(&mut self, tool: Tool, w: &mut Window, cx: &mut Context<Self>) {
        self.set_tool(if self.tool == tool { Tool::None } else { tool }, w, cx);
    }

    pub(super) fn set_tool(&mut self, tool: Tool, w: &mut Window, cx: &mut Context<Self>) {
        // Reopening the keyboard while composing must preserve marked IME text.
        if self.tool != tool {
            match self.tool {
                Tool::Compose => self.draft.update(cx, |edit, cx| edit.unmark_text(w, cx)),
                Tool::Find => {
                    self.search_update = None;
                    self.query
                        .update(cx, |field, cx| field.set_value_silent("", cx));
                }
                _ => {}
            }
            self.inspection = Default::default();
            self.wheel_fraction = 0.;
            self.tool = tool;
        }
        let focus = match tool {
            Tool::Compose => Some(self.draft.read(cx).focus_handle(cx)),
            Tool::Find => Some(self.query.read(cx).focus_handle(cx)),
            Tool::None | Tool::Keys | Tool::Select => None,
        };
        if let Some(focus) = focus {
            focus.focus(w, cx);
            w.request_virtual_keyboard();
        } else {
            self.dismiss_keyboard(w, cx);
        }
        cx.notify();
    }

    pub(super) fn search_field(w: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let field = cx.new(|cx| {
            InputState::new(cx)
                .size(ComponentSize::Lg)
                .placeholder("Find in terminal")
                .clearable(true)
        });
        cx.subscribe_in(&field, w, |s, _, event: &InputEvent, w, cx| {
            if s.tool != Tool::Find {
                return;
            }
            match event {
                InputEvent::CommittedChange(query) => {
                    s.inspection.find(&s.screen.viewer, query, true);
                }
                InputEvent::Submit(_) => s.dismiss_keyboard(w, cx),
                _ => return,
            }
            cx.notify();
        })
        .detach();
        field
    }

    pub(super) fn output_changed(&mut self, cx: &mut Context<Self>) {
        // Never retain a selection against grid coordinates that might now refer to new text.
        if self.tool == Tool::Select {
            self.inspection = Default::default();
        }
        if self.tool != Tool::Find || self.search_update.is_some() {
            return;
        }
        self.search_update = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let _ = this.update(cx, |s, cx| {
                s.search_update = None;
                s.inspection
                    .find(&s.screen.viewer, s.query.read(cx).value(), false);
                cx.notify();
            });
        }));
    }

    pub(super) fn search_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .px(px(8.))
            .h(px(62.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(div().flex_1().min_w_0().child(input(&self.query).w_full()))
            .when(!self.query.read(cx).value().is_empty(), |s| {
                s.child(
                    div()
                        .ml(px(6.))
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(self.inspection.count()),
                )
            })
            .child(self.button(
                "prev",
                LucideIcon::ChevronUp,
                "Previous match",
                |s, _, cx| {
                    s.inspection.step(false);
                    cx.notify()
                },
                cx,
            ))
            .child(self.button(
                "next",
                LucideIcon::ChevronDown,
                "Next match",
                |s, _, cx| {
                    s.inspection.step(true);
                    cx.notify()
                },
                cx,
            ))
            .child(self.button(
                "close-find",
                LucideIcon::X,
                "Close search",
                |s, w, cx| s.set_tool(Tool::None, w, cx),
                cx,
            ))
    }

    pub(super) fn selection_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.inspection.current().is_some();
        div()
            .flex()
            .items_center()
            .h(px(62.))
            .px(px(8.))
            .gap(px(8.))
            .flex_shrink_0()
            .child(self.button(
                "close-selection",
                LucideIcon::X,
                "Cancel selection",
                |s, w, cx| s.set_tool(Tool::None, w, cx),
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(rgb(MUTED))
                    .text_size(px(13.))
                    .child(if selected {
                        "Tap to adjust the range"
                    } else {
                        "Tap a word to select it"
                    }),
            )
            .child(
                div()
                    .id("copy-text")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(44.))
                    .px(px(14.))
                    .rounded(px(13.))
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .bg(rgb(TEXT))
                    .text_color(rgb(BLACK))
                    .child(if selected { "Copy" } else { "Copy screen" })
                    .on_click(cx.listener(|s, _, w, cx| {
                        let text = s.inspection.text(&s.screen.viewer);
                        if !text.is_empty() {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                        s.set_tool(Tool::None, w, cx);
                    })),
            )
    }

    pub(super) fn shortcut(
        &mut self,
        key: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = key.modifiers;
        if self.page != Page::Terminal
            || self.job.is_some()
            || !matches!(self.tool, Tool::None | Tool::Keys)
            || !(m.platform || (m.control && m.shift))
        {
            return false;
        }
        match key.key.as_str() {
            "f" => self.set_tool(Tool::Find, w, cx),
            "r" => self.reconnect(cx),
            "p" => self.switch_session(w, cx),
            "l" if m.shift => {
                self.open_menu(w, cx);
                self.open_notes(w, cx);
            }
            "w" => self.back(w, cx),
            "-" | "=" | "+" | "0" => {
                match key.key.as_str() {
                    "0" => self.zoom = Zoom::default(),
                    "-" => self.zoom.adjust(-1.),
                    _ => self.zoom.adjust(1.),
                }
                cx.notify();
            }
            _ => return false,
        }
        true
    }

    pub(super) fn send_key(&mut self, key: &Keystroke, cx: &mut Context<Self>) {
        let Some(live) = self.live.as_ref().filter(|l| l.can_send()) else {
            return;
        };
        let bytes = keys::encode(key, *self.screen.viewer.term().mode()).or_else(|| {
            if key.modifiers.platform || key.modifiers.control || key.modifiers.alt {
                return None;
            }
            key.key_char.as_ref().map(|s| s.as_bytes().to_vec())
        });
        if let Some(data) = bytes {
            live.key(data);
            self.viewport = Viewport::default();
            cx.notify();
        }
    }

    pub(super) fn keys(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.live.as_ref().is_some_and(Live::can_send);
        let mut strip = div()
            .flex()
            .flex_col()
            .px(px(8.))
            .pt(px(8.))
            .gap(px(5.))
            .flex_shrink_0();
        for row in [
            [
                ("Esc", "escape"),
                ("Tab", "tab"),
                ("←", "left"),
                ("↑", "up"),
                ("↓", "down"),
                ("→", "right"),
            ],
            [
                ("⌃C", "ctrl-c"),
                ("⌃D", "ctrl-d"),
                ("⌃L", "ctrl-l"),
                ("⌥←", "alt-left"),
                ("⌥→", "alt-right"),
                ("↵", "enter"),
            ],
            [
                ("Home", "home"),
                ("End", "end"),
                ("PgUp", "pageup"),
                ("PgDn", "pagedown"),
                ("⌫", "backspace"),
                ("Del", "delete"),
            ],
        ] {
            let mut line = div().flex().gap(px(5.)).h(px(44.));
            for (label, key) in row {
                line = line.child(
                    div()
                        .id(key)
                        .aria_label(key)
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(10.))
                        .bg(rgb(BORDER))
                        .text_size(px(if label.len() > 3 { 12. } else { 15. }))
                        .text_color(rgb(if enabled { TEXT } else { MUTED }))
                        .child(label)
                        .when(enabled, |s| {
                            s.active(|s| s.bg(rgb(0x494949))).on_click(cx.listener(
                                move |s, _, _, cx| {
                                    if let Ok(k) = Keystroke::parse(key) {
                                        s.send_key(&k, cx)
                                    }
                                },
                            ))
                        }),
                );
            }
            strip = strip.child(line);
        }
        strip
    }
}

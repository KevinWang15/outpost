//! Explicit terminal actions. Reading, searching and composing never emit keystrokes.
use super::*;
use gpui::components::{InputEvent, input};
use outpost_terminal_view::keys;

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Tool {
    None,
    Direct,
    Compose,
    Find,
    Select,
    Keys,
}

const ARROWS: [(&str, &str); 6] = [
    ("Esc", "escape"),
    ("Tab", "tab"),
    ("←", "left"),
    ("↑", "up"),
    ("↓", "down"),
    ("→", "right"),
];

impl Phone {
    pub(super) fn toggle_tool(&mut self, tool: Tool, w: &mut Window, cx: &mut Context<Self>) {
        self.set_tool(if self.tool == tool { Tool::None } else { tool }, w, cx);
    }

    pub(super) fn set_tool(&mut self, tool: Tool, w: &mut Window, cx: &mut Context<Self>) {
        // Reopening the keyboard while composing must preserve marked IME text.
        if self.tool != tool {
            match self.tool {
                Tool::Direct => self.ime = Default::default(),
                Tool::Compose => {
                    self.close_editor(cx);
                    self.draft.update(cx, |edit, cx| edit.unmark_text(w, cx));
                }
                Tool::Find => {
                    self.search_update = None;
                    self.query
                        .update(cx, |field, cx| field.set_value_silent("", cx));
                }
                _ => {}
            }
            self.inspection = Default::default();
            self.wheel = Default::default();
            self.tool = tool;
        }
        let focus = match tool {
            Tool::Direct => Some(self.focus.clone()),
            Tool::Compose if self.editor.native.is_some() => None,
            Tool::Compose => Some(self.draft.read(cx).focus_handle(cx)),
            Tool::Find => Some(self.query.read(cx).focus_handle(cx)),
            Tool::None | Tool::Keys | Tool::Select => None,
        };
        if let Some(focus) = focus {
            focus.focus(w, cx);
            if let Some(platform) = &self.platform {
                (platform.show_keyboard)(w);
            } else {
                w.request_virtual_keyboard();
            }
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
                    if !query.is_empty()
                        && let Some(live) = &s.live
                    {
                        live.load_history(&mut s.screen, true);
                    }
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
                let query = s.query.read(cx).value();
                if !query.is_empty()
                    && let Some(live) = &s.live
                {
                    live.load_history(&mut s.screen, true);
                }
                let reveal = s.inspection.current().is_none();
                s.inspection.find(&s.screen.viewer, query, reveal);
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
                        .child(if self.screen.loading_history {
                            "…".into()
                        } else {
                            self.inspection.count()
                        }),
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
            || !matches!(self.tool, Tool::None | Tool::Keys | Tool::Direct)
            || !(m.platform || (m.control && m.shift))
        {
            return false;
        }
        match key.key.as_str() {
            "v" => self.paste_terminal(w, cx),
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
        let bytes = keys::encode(key, *self.screen.viewer.term().mode()).or_else(|| {
            if key.modifiers.platform || key.modifiers.control || key.modifiers.alt {
                return None;
            }
            key.key_char.as_ref().map(|s| s.as_bytes().to_vec())
        });
        if let Some(data) = bytes {
            self.write_terminal(data, cx);
        }
    }

    pub(super) fn write_terminal(&mut self, data: Vec<u8>, cx: &mut Context<Self>) {
        if self.can_type()
            && !data.is_empty()
            && let Some(live) = &self.live
        {
            live.key(data);
            self.viewport = Viewport::default();
            cx.notify();
        }
    }

    pub(super) fn direct_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .px(px(6.))
            .h(px(super::chrome::TOOLBAR_HEIGHT))
            .child(self.key_row(ARROWS, cx).flex_1())
            .child(self.button(
                "keys",
                LucideIcon::SquareTerminal,
                "More terminal keys",
                |s, w, cx| s.set_tool(Tool::Keys, w, cx),
                cx,
            ))
            .child(self.button(
                "paste-terminal",
                LucideIcon::ClipboardPaste,
                "Paste into terminal",
                |s, w, cx| s.paste_terminal(w, cx),
                cx,
            ))
            .child(self.button(
                "hide-terminal",
                LucideIcon::KeyboardOff,
                "Dismiss keyboard",
                |s, w, cx| s.set_tool(Tool::None, w, cx),
                cx,
            ))
    }

    fn key_row(&self, row: [(&'static str, &'static str); 6], cx: &mut Context<Self>) -> Div {
        let enabled = self.can_type();
        let mut line = div().flex().gap(px(4.)).h(px(44.));
        for (label, key) in row {
            let icon = match key {
                "left" => Some(LucideIcon::ArrowLeft),
                "right" => Some(LucideIcon::ArrowRight),
                "up" => Some(LucideIcon::ArrowUp),
                "down" => Some(LucideIcon::ArrowDown),
                "backspace" => Some(LucideIcon::Delete),
                "enter" => Some(LucideIcon::CornerDownLeft),
                _ => None,
            };
            let color = if enabled { TEXT } else { MUTED };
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
                    .border_1()
                    .border_color(rgb(STROKE))
                    .text_size(px(if label.chars().count() > 3 { 12. } else { 14. }))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(color))
                    .when_some(icon, |s, icon| {
                        s.child(lucide_icon(icon).size(px(17.)).color(rgb(color)))
                    })
                    .when(icon.is_none(), |s| s.child(label))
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

        line
    }

    pub(super) fn keys(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut strip = div()
            .flex()
            .flex_col()
            .px(px(8.))
            .pt(px(8.))
            .gap(px(5.))
            .flex_shrink_0();
        for row in [
            ARROWS,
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
            strip = strip.child(self.key_row(row, cx));
        }
        strip
    }
}

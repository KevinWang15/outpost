//! Explicit terminal actions. Reading, searching and composing never emit keystrokes.
use super::*;
use gpui::components::InputEvent;

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Tool {
    None,
    Direct,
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
        if matches!(tool, Tool::Keys | Tool::Direct | Tool::Compose)
            && self.viewport.at_live_end()
            && let Some(live) = &self.live
        {
            live.observe();
        }
        // Reopening the keyboard while composing must preserve marked IME text.
        if self.tool != tool {
            match self.tool {
                Tool::Keys => self.keyboard = Default::default(),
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
            self.reading = Default::default();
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
            if self.editor.native.is_some() && tool == Tool::Find {
                w.dismiss_virtual_keyboard();
            } else if let Some(platform) = &self.platform {
                (platform.show_keyboard)(w);
            } else {
                w.request_virtual_keyboard();
            }
        } else {
            self.dismiss_keyboard(w, cx);
        }
        cx.notify();
    }

    pub(super) fn search_field(w: &mut Window, cx: &mut Context<Self>) -> Field<InputState> {
        let field = cx.new(|cx| {
            InputState::new(cx)
                .size(ComponentSize::Lg)
                .placeholder(field::FIND_HINT)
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
        Field::new(field, field::FIND_HINT, EditorKind::Find, 1)
    }

    pub(super) fn output_changed(&mut self, cx: &mut Context<Self>) {
        // Never retain a selection against grid coordinates that might now refer to new text.
        if self.tool == Tool::Select {
            self.reading = Default::default();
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
        let options = self.inspection.options;
        let switches = [
            ("Case", options.case_sensitive),
            ("Whole word", options.whole_word),
            ("Regex", options.regex),
        ];
        let filters = div()
            .px(px(12.))
            .flex()
            .gap(px(6.))
            .h(px(42.))
            .items_center()
            .children(switches.into_iter().map(|(name, on)| {
                div()
                    .id(name)
                    .aria_label(name)
                    .aria_selected(on)
                    .text_size(px(13.))
                    .rounded(px(10.))
                    .px(px(13.))
                    .py(px(8.))
                    .bg(rgb(if on { TEXT } else { SURFACE }))
                    .text_color(rgb(if on { BLACK } else { TEXT }))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        let opts = &mut s.inspection.options;
                        let flag = match name {
                            "Case" => &mut opts.case_sensitive,
                            "Regex" => &mut opts.regex,
                            _ => &mut opts.whole_word,
                        };
                        *flag = !*flag;
                        s.inspection
                            .find(&s.screen.viewer, s.query.read(cx).value(), true);
                        cx.notify()
                    }))
            }));
        let search = div()
            .flex()
            .items_center()
            .px(px(8.))
            .h(px(54.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(div().flex_1().min_w_0().child(self.query.view(cx)))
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
            ));
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .child(search)
            .child(filters)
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
            "l" if m.shift && self.parent.is_none() => {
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
}

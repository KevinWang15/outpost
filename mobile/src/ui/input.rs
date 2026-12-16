//! Compose keeps a local draft. Only a tap on Send submits a prompt.
use super::*;
use gpui::components::text_box;

impl Phone {
    // GPUI turns the touch that stops a fling into a scroll, even over a
    // stationary toolbar. Only a short, motionless start/end pair is a tap.
    fn tapped_during_scroll(&mut self, e: &ScrollEvent) -> bool {
        let start = self.interrupted_scroll.take();
        if e.source != ScrollSource::Touch
            || !matches!(e.delta, ScrollDelta::Pixels(delta) if delta == Point::default())
        {
            return false;
        }
        match e.touch_phase {
            TouchPhase::Started => {
                self.interrupted_scroll = Some((e.position, web_time::Instant::now()));
                false
            }
            TouchPhase::Ended => start.is_some_and(|(at, time)| {
                at == e.position && time.elapsed() < GestureTuning::default().long_press_duration
            }),
            _ => false,
        }
    }

    pub(super) fn placeholder(live: bool) -> &'static str {
        if live {
            "Message the agent"
        } else {
            "Try typing here"
        }
    }

    pub(super) fn new_editor(live: bool, cx: &mut Context<Self>) -> Entity<TextBoxState> {
        let editor = cx.new(|cx| {
            TextBoxState::new(cx)
                .size(ComponentSize::Xl)
                .auto_grow(1, 3)
                .soft_wrap(true)
                .submit_on_enter(false)
                .placeholder(Self::placeholder(live))
        });
        cx.subscribe(&editor, |s, _, event: &TextBoxEvent, cx| {
            if matches!(event, TextBoxEvent::Change(_)) {
                s.queue_recent(cx);
            }
        })
        .detach();
        cx.observe(&editor, |s, _, cx| {
            s.sync_draft(cx);
            cx.notify()
        })
        .detach();
        editor
    }

    pub fn compose(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.set_tool(Tool::Compose, w, cx);
    }

    pub fn draft_editor(&self) -> &Entity<TextBoxState> {
        &self.draft
    }

    pub(super) fn dismiss_keyboard(&self, w: &mut Window, cx: &mut Context<Self>) {
        w.dismiss_virtual_keyboard();
        self.focus.focus(w, cx);
    }

    fn send(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.dictation.busy() || !self.read_editor(cx) {
            return;
        }
        let Some(live) = &mut self.live else { return };
        if !live.can_send()
            || self
                .draft
                .update(cx, |edit, cx| edit.marked_text_range(w, cx).is_some())
        {
            return;
        }
        self.notice = None;
        live.submit(
            self.draft.read(cx).value(),
            self.screen.viewer.bracketed_paste(),
        );
        if live.submitting {
            self.queue_recent(cx);
            self.set_tool(Tool::None, w, cx);
        }
        cx.notify();
    }

    pub(super) fn compose_button(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let composing = self.tool == Tool::Compose;
        let primary = !composing && (self.can_type() || self.page == Page::Preview);
        let label = if composing {
            "Done"
        } else if !self.draft.read(cx).value().is_empty() && self.page == Page::Terminal {
            "Draft"
        } else {
            "Compose"
        };
        div()
            .id("compose")
            .aria_label(label)
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .h(px(44.))
            .min_w(px(52.))
            .px(px(12.))
            .rounded_full()
            .gap(px(7.))
            .bg(rgb(if primary { TEXT } else { BORDER }))
            .text_color(rgb(if primary { BLACK } else { TEXT }))
            .active(move |s| s.bg(rgb(if primary { 0xbdbdbd } else { STROKE })))
            .on_scroll(cx.listener(|s, e: &ScrollEvent, w, cx| {
                if s.tool != Tool::Compose && s.tapped_during_scroll(e) {
                    s.compose(w, cx);
                }
            }))
            .on_click(cx.listener(|s, _, w, cx| {
                s.toggle_tool(Tool::Compose, w, cx);
            }))
            .child(
                lucide_icon(if composing {
                    LucideIcon::KeyboardOff
                } else {
                    LucideIcon::SquarePen
                })
                .size(px(18.))
                .color(rgb(if primary { BLACK } else { TEXT })),
            )
            .when(!compact, |s| {
                s.child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label),
                )
            })
    }

    pub(super) fn editor(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.page == Page::Preview;
        let voice = self.dictation.backend.is_some();
        let active = !self.dictation.busy()
            && !self.editor.marked
            && self.live.as_ref().is_some_and(Live::can_send)
            && !self.draft.read(cx).value().trim().is_empty();
        let waiting = self.live.as_ref().is_some_and(|live| live.submitting);
        div()
            .flex()
            .flex_shrink_0()
            .items_end()
            .px(px(10.))
            // A one-line draft replaces the toolbar without moving the grid.
            .min_h(px(super::chrome::TOOLBAR_HEIGHT))
            .py((px(super::chrome::TOOLBAR_HEIGHT) - ComponentSize::Xl.height()) / 2.)
            .gap(px(6.))
            .when(!preview, |s| {
                s.child(self.button(
                    "hide",
                    LucideIcon::KeyboardOff,
                    "Dismiss keyboard",
                    |s, w, cx| s.set_tool(Tool::None, w, cx),
                    cx,
                ))
            })
            // On compact phones the native edit menu still provides Paste.
            .when(!voice || width >= px(375.), |s| {
                s.child(self.button(
                    "paste",
                    LucideIcon::ClipboardPaste,
                    "Paste into draft",
                    |s, w, cx| {
                        if let Some(native) = &s.editor.native {
                            (native.paste)();
                        } else if let Some(text) =
                            cx.read_from_clipboard().and_then(|item| item.text())
                        {
                            s.draft.update(cx, |edit, cx| {
                                edit.replace_text_in_range(None, &text, w, cx)
                            });
                        }
                    },
                    cx,
                ))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(if self.editor.native.is_some() {
                        self.native_editor(cx).into_any_element()
                    } else {
                        text_box(&self.draft).w_full().into_any_element()
                    }),
            )
            .when(voice, |s| s.child(self.microphone(cx)))
            .when(preview, |s| s.child(self.compose_button(voice, cx)))
            .when(!preview, |s| {
                s.child(
                    div()
                        .id("send")
                        .aria_label(if waiting { "Sending" } else { "Send prompt" })
                        .size(px(46.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(rgb(if active { WHITE } else { BORDER }))
                        .when(active, |s| {
                            s.cursor_pointer()
                                .active(|s| s.bg(rgb(MUTED)))
                                .on_click(cx.listener(|s, _, w, cx| s.send(w, cx)))
                        })
                        .child(
                            lucide_icon(if waiting {
                                LucideIcon::Clock
                            } else {
                                LucideIcon::ArrowUp
                            })
                            .size(px(21.))
                            .color(rgb(if active {
                                BLACK
                            } else {
                                MUTED
                            })),
                        ),
                )
            })
    }
}

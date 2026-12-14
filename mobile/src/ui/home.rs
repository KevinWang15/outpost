//! Account entry and shared notices.
use super::*;
use gpui::components::text_box;
impl Phone {
    pub(super) fn banner(&self, message: String, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .pl(px(16.))
            .pr(px(6.))
            .py(px(5.))
            .bg(rgb(BORDER))
            .child(
                div()
                    .text_size(px(14.))
                    .flex_1()
                    .min_w_0()
                    .max_h(px(98.))
                    .id("notice")
                    .overflow_y_scroll()
                    .child(message),
            )
            .child(self.button(
                "close-notice",
                LucideIcon::X,
                "Dismiss",
                |s, _, cx| {
                    s.notice = None;
                    if let Some(live) = &mut s.live {
                        live.message = None;
                    }
                    cx.notify();
                },
                cx,
            ))
    }

    fn welcome_brand(&self, short: bool) -> Div {
        let mut logo =
            div().child(img(self.logo.0.clone()).size(px(if short { 36. } else { 76. })));
        if !short {
            for (diameter, stroke, fill) in [
                (110., 0x343434, 0x1b1b1b),
                (146., 0x252525, 0x131313),
                (182., 0x191919, 0x0f0f0f),
            ] {
                logo = div()
                    .size(px(diameter))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(fill))
                    .border_1()
                    .border_color(rgb(stroke))
                    .child(logo);
            }
        }
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .when(!short, |s| s.flex_col())
            .child(logo)
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(if short { 24. } else { 36. }))
                    .text_color(rgb(WHITE))
                    .child("Outpost"),
            )
    }

    fn address_form(&self, busy: bool, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(44.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(15.))
                            .child("Server or Gateway"),
                    )
                    .child(
                        div()
                            .id("paste-address")
                            .aria_label("Paste server address")
                            .h_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(14.))
                            .text_color(rgb(MUTED))
                            .active(|d| d.text_color(rgb(WHITE)))
                            .child(
                                lucide_icon(LucideIcon::ClipboardPaste)
                                    .size(px(16.))
                                    .color(rgb(MUTED)),
                            )
                            .child("Paste")
                            .when(!busy, |s| {
                                s.on_click(cx.listener(|s, _, _, cx| {
                                    // Pasting an address never submits the form or opens the browser.
                                    let text = cx
                                        .read_from_clipboard()
                                        .and_then(|item| item.text())
                                        .unwrap_or_default();
                                    let address = text.trim();
                                    if address.is_empty()
                                        || address.contains(['\r', '\n'])
                                        || address.len() > 2048
                                    {
                                        s.notice =
                                            Some("Copy a single server address first.".into());
                                    } else {
                                        s.address.update(cx, |field, cx| {
                                            field.set_value_silent(address.to_owned(), cx)
                                        });
                                        s.notice = None;
                                    }
                                    cx.notify();
                                }))
                            }),
                    ),
            )
            .child(text_box(&self.address).w_full())
            .when(
                self.platform.is_some_and(|p| p.login_store.is_some()),
                |s| {
                    s.child(
                        div()
                            .id("remember")
                            .aria_label("Stay signed in")
                            .aria_selected(self.remember)
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(56.))
                            .text_size(px(15.))
                            .child("Stay signed in")
                            .child(controls::toggle(self.remember))
                            .when(!busy, |s| {
                                s.on_click(cx.listener(|s, _, _, cx| {
                                    s.remember = !s.remember;
                                    cx.notify();
                                }))
                            }),
                    )
                },
            )
    }

    pub(super) fn welcome(&self, height: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let short = height < px(610.);
        let busy = self.job.is_some() || self.storing;
        let waiting = self.signing_in.is_some();
        let action = if self.storing {
            "Checking sign-in…"
        } else if busy {
            "Connecting…"
        } else if waiting {
            "Open browser"
        } else {
            "Continue"
        };
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(460.))
            .px(px(24.))
            .py(px(12.))
            .when(height >= px(330.), |s| s.child(self.welcome_brand(short)))
            .child(
                div()
                    .mt(px(if short { 12. } else { 30. }))
                    .when(!waiting, |s| s.child(self.address_form(busy, cx)))
                    .when(waiting, |s| {
                        s.text_center()
                            .child(
                                div()
                                    .text_size(px(17.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Finish signing in with your browser"),
                            )
                            .child(
                                div()
                                    .mt(px(6.))
                                    .truncate()
                                    .text_size(px(15.))
                                    .text_color(rgb(MUTED))
                                    .child(self.address.read(cx).value().to_owned()),
                            )
                    }),
            )
            .when_some(self.notice.clone(), |s, msg| {
                s.child(
                    div()
                        .mt(px(8.))
                        .rounded(px(12.))
                        .bg(rgb(SURFACE))
                        .p(px(12.))
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .child(msg),
                )
            })
            .child(
                controls::action("continue", action, !busy)
                    .mt(px(if waiting { 22. } else { 12. }))
                    .h(px(52.))
                    .gap(px(8.))
                    .text_size(px(16.))
                    .when(!busy, |s| {
                        s.child(
                            lucide_icon(if waiting {
                                LucideIcon::ExternalLink
                            } else {
                                LucideIcon::ArrowRight
                            })
                            .size(px(18.))
                            .color(rgb(BLACK)),
                        )
                    })
                    .on_click(cx.listener(|s, _, w, cx| s.connect(w, cx))),
            )
            .when(!short && !waiting, |s| {
                s.child(
                    div()
                        .mt(px(14.))
                        .text_center()
                        .text_color(rgb(MUTED))
                        .text_size(px(14.))
                        .child("You’ll sign in through your browser."),
                )
            });
        div()
            .id("welcome")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .child(div().flex_1().min_h(px(0.)))
            .child(body.flex_shrink_0())
            .child(div().flex_1().min_h(px(0.)))
            .child(
                div()
                    .id("preview")
                    .when(self.storing, |s| s.invisible())
                    .h(px(46.))
                    .px(px(18.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(STROKE))
                    .mb(px(if short { 12. } else { 18. }))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_color(rgb(MUTED))
                    .text_size(px(15.))
                    .cursor_pointer()
                    .active(|s| s.bg(rgb(BORDER)).text_color(rgb(WHITE)))
                    .child(
                        lucide_icon(if waiting || busy || self.account.is_some() {
                            LucideIcon::X
                        } else {
                            LucideIcon::SquareTerminal
                        })
                        .size(px(18.))
                        .color(rgb(MUTED)),
                    )
                    .child(if self.account.is_some() {
                        "Back to accounts"
                    } else if waiting || busy {
                        "Cancel"
                    } else {
                        "Preview terminal"
                    })
                    .on_click(cx.listener(|s, _, w, cx| {
                        if s.storing {
                            return;
                        }
                        if s.account.is_some() {
                            s.cancel_add_account(w, cx);
                        } else if s.job.is_some() || s.signing_in.is_some() {
                            s.job = None;
                            s.signing_in = None;
                            cx.notify();
                        } else {
                            s.preview(w, cx);
                        }
                    })),
            )
    }
}

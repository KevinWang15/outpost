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

    pub(super) fn welcome(&self, height: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let short = height < px(465.);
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
            .px(px(28.))
            .py(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(if short { 12. } else { 18. }))
                    .when(!short, |s| s.flex_col())
                    .child(img(self.logo.0.clone()).size(px(if short { 38. } else { 78. })))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(if short { 24. } else { 34. }))
                            .text_color(rgb(WHITE))
                            .child("Outpost"),
                    ),
            )
            .child(
                div()
                    .mt(px(if short { 20. } else { 48. }))
                    .mb(px(10.))
                    .text_size(px(15.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(if waiting {
                        "Approve sign-in in your browser"
                    } else {
                        "Server address"
                    }),
            )
            .when(!waiting, |s| s.child(text_box(&self.address).w_full()))
            .when(waiting, |s| {
                s.child(
                    div()
                        .truncate()
                        .text_size(px(15.))
                        .text_color(rgb(MUTED))
                        .child(self.address.read(cx).value().to_owned()),
                )
            })
            .when(
                !waiting && self.platform.is_some_and(|p| p.login_store.is_some()),
                |s| {
                    s.child(
                        div()
                            .id("remember")
                            .aria_label("Stay signed in")
                            .aria_selected(self.remember)
                            .flex()
                            .items_center()
                            .mt(px(4.))
                            .h(px(44.))
                            .gap(px(9.))
                            .text_size(px(14.))
                            .text_color(rgb(TEXT))
                            .child(
                                lucide_icon(if self.remember {
                                    LucideIcon::SquareCheck
                                } else {
                                    LucideIcon::Square
                                })
                                .size(px(18.))
                                .color(rgb(if self.remember { WHITE } else { MUTED })),
                            )
                            .child("Stay signed in")
                            .when(!busy, |s| {
                                s.on_click(cx.listener(|s, _, _, cx| {
                                    s.remember = !s.remember;
                                    cx.notify();
                                }))
                            }),
                    )
                },
            )
            .when_some(self.notice.clone(), |s, msg| {
                s.child(div().mt(px(10.)).text_size(px(14.)).child(msg))
            })
            .child(
                div()
                    .id("continue")
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(14.))
                    .mt(px(if waiting { 16. } else { 4. }))
                    .h(px(52.))
                    .flex_shrink_0()
                    .gap(px(8.))
                    .cursor_pointer()
                    .bg(rgb(if busy { MUTED } else { 0xf5f5f5 }))
                    .active(|s| s.bg(rgb(TEXT)))
                    .text_color(rgb(BLACK))
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(action)
                    .when(!busy, |s| {
                        s.child(
                            lucide_icon(LucideIcon::ArrowRight)
                                .size(px(17.))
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
                    .h(px(54.))
                    .mb(px(if short { 0. } else { 18. }))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_color(rgb(MUTED))
                    .text_size(px(15.))
                    .cursor_pointer()
                    .active(|s| s.text_color(rgb(WHITE)))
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

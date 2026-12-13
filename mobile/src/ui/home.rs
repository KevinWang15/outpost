//! Account entry and a searchable, virtualized session list.
use super::*;
use gpui::components::text_box;
use outpost_native_ui::agent_mark::AgentMark;
use std::time::{SystemTime, UNIX_EPOCH};

fn last_used(at: Option<f64>) -> String {
    let Some(ms) = at else { return String::new() };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    match now.as_secs().saturating_sub((ms / 1000.) as u64) {
        0..60 => "Now".into(),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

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
                        lucide_icon(if waiting || busy {
                            LucideIcon::X
                        } else {
                            LucideIcon::SquareTerminal
                        })
                        .size(px(18.))
                        .color(rgb(MUTED)),
                    )
                    .child(if waiting || busy {
                        "Cancel"
                    } else {
                        "Preview terminal"
                    })
                    .on_click(cx.listener(|s, _, w, cx| {
                        if s.storing {
                            return;
                        }
                        if s.job.is_some() || s.signing_in.is_some() {
                            s.job = None;
                            s.signing_in = None;
                            cx.notify();
                        } else {
                            s.preview(w, cx);
                        }
                    })),
            )
    }

    pub(super) fn sessions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let account = self.account.as_ref().expect("account for list");
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let rows: Vec<_> = self
            .catalogue
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, v)| {
                query.is_empty()
                    || [
                        &v.title,
                        &v.detail,
                        &v.tool,
                        v.machine.as_ref().unwrap_or(&v.title),
                    ]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect();
        let empty = rows.is_empty();
        let list = uniform_list(
            "sessions-list",
            rows.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|i| {
                        s.catalogue
                            .sessions
                            .get(rows[i])
                            .map(|v| s.row(v.clone(), i, cx))
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .pl(px(21.))
                    .pr(px(12.))
                    .py(px(16.))
                    .child(img(self.logo.0.clone()).size(px(32.)))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(29.))
                            .text_color(rgb(WHITE))
                            .child("Sessions"),
                    )
                    .child(self.button(
                        "refresh",
                        LucideIcon::RefreshCw,
                        "Refresh sessions",
                        |s, _, cx| s.refresh(cx),
                        cx,
                    ))
                    .child(self.button(
                        "new",
                        LucideIcon::Plus,
                        "New session",
                        Self::begin_creation,
                        cx,
                    )),
            )
            .child(
                div()
                    .px(px(20.))
                    .pb(px(16.))
                    .child(gpui::components::input(&self.filter).w_full()),
            )
            .when_some(self.notice.clone(), |s, msg| s.child(self.banner(msg, cx)))
            .when(!empty, |s| s.child(list))
            .when(empty, |s| {
                s.child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(12.))
                        .text_color(rgb(MUTED))
                        .child(
                            lucide_icon(LucideIcon::SquareTerminal)
                                .size(px(30.))
                                .color(rgb(MUTED)),
                        )
                        .child(if self.job.is_some() {
                            "Loading sessions…"
                        } else if !query.is_empty() {
                            "No matching sessions"
                        } else {
                            "No sessions available"
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .px(px(18.))
                    .gap(px(12.))
                    .h(px(72.))
                    .flex_shrink_0()
                    .child(
                        lucide_icon(LucideIcon::Server)
                            .size(px(20.))
                            .color(rgb(MUTED)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .truncate()
                                    .child(account.name().to_owned()),
                            )
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .text_size(px(13.))
                                    .truncate()
                                    .child(account.server().to_owned()),
                            ),
                    )
                    .child(self.button("logout", LucideIcon::LogOut, "Sign out", Self::logout, cx)),
            )
    }

    fn row(&self, v: SessionChoice, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let mark = AgentMark::get(Some(&v.tool));
        let machine = v.machine.as_deref().unwrap_or_default();
        let title = v
            .title
            .strip_suffix(&format!(" · {machine}"))
            .unwrap_or(&v.title)
            .to_owned();
        let tool = outpost_protocol::harness::HarnessId::from_str_id(&v.tool)
            .map(|id| id.label())
            .unwrap_or(&v.tool);
        let subtitle = if self.drafts.contains_key(&v.id) {
            format!("Draft  ·  {machine}")
        } else {
            format!("{tool}  ·  {machine}")
        };
        div()
            .id(("session", i))
            .w_full()
            .h(px(80.))
            .px(px(20.))
            .gap(px(14.))
            .flex()
            .items_center()
            .cursor_pointer()
            .active(|s| s.bg(rgb(BORDER)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(44.))
                    .flex_shrink_0()
                    .rounded(px(13.))
                    .bg(rgb(0x1c1c1c))
                    .when_some(mark, |s, mark| s.child(mark.icon(24.)))
                    .when(mark.is_none(), |s| {
                        s.child(lucide_icon(LucideIcon::SquareTerminal).size(px(22.)))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(17.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(WHITE))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(MUTED))
                                    .text_size(px(14.))
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(MUTED))
                            .child(last_used(v.last_used_at)),
                    )
                    .child(
                        lucide_icon(LucideIcon::ChevronRight)
                            .size(px(16.))
                            .color(rgb(0x777777)),
                    ),
            )
            .on_click(cx.listener(move |s, _, w, cx| s.open(v.clone(), w, cx)))
            .into_any_element()
    }
}

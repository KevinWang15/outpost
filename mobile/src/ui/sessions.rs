//! Searchable, virtualized account catalogue and attention filter.
use super::*;
use outpost_client::activity::Status as TurnStatus;
use outpost_native_ui::agent_mark::AgentMark;
use outpost_protocol::activity::{ActivityState, BlockedKind};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn activity_label(status: TurnStatus) -> String {
    if status.state == ActivityState::Finished {
        "Turn finished".into()
    } else {
        status.label()
    }
}

fn marker(status: TurnStatus) -> LucideIcon {
    match status.state {
        ActivityState::Finished => LucideIcon::CircleCheck,
        ActivityState::Error => LucideIcon::CircleX,
        ActivityState::Waiting => match status.blocked_kind {
            Some(BlockedKind::Auth) => LucideIcon::LockKeyhole,
            Some(BlockedKind::Permission) => LucideIcon::ShieldCheck,
            _ => LucideIcon::CircleQuestionMark,
        },
        ActivityState::Working => LucideIcon::LoaderCircle,
        _ => LucideIcon::CircleDashed,
    }
}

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
    pub(super) fn sessions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let account = self.account.as_ref().expect("account for list");
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let activity = &self.alerts.activity;
        let count = self
            .catalogue
            .sessions
            .iter()
            .filter(|v| activity.needs(&v.id))
            .count();
        let (empty, list) = self.session_list(&query, false, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .pl(px(18.))
                    .pr(px(12.))
                    .py(px(16.))
                    .child(
                        div()
                            .mr(px(8.))
                            .child(img(self.logo.0.clone()).size(px(30.))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(25.))
                            .text_color(rgb(WHITE))
                            .child("Sessions"),
                    )
                    .child(self.button(
                        "alert-settings",
                        if activity.preferences.muted {
                            LucideIcon::BellOff
                        } else {
                            LucideIcon::Bell
                        },
                        "In-app alerts",
                        |s, w, cx| {
                            s.dismiss_keyboard(w, cx);
                            s.page = Page::Alerts {
                                from_accounts: false,
                            };
                            cx.notify();
                        },
                        cx,
                    ))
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
                    .pb(px(10.))
                    .child(gpui::components::input(&self.filter).w_full()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .px(px(18.))
                    .gap(px(6.))
                    .h(px(46.))
                    .flex_shrink_0()
                    .children([false, true].into_iter().map(|needs| {
                        let selected = activity.needs_only == needs;
                        let name = if needs {
                            format!("Needs you  {count}")
                        } else {
                            "All".into()
                        };
                        div()
                            .id(("activity-filter", needs as usize))
                            .aria_selected(selected)
                            .aria_label(name.clone())
                            .cursor_pointer()
                            .h(px(44.))
                            .flex()
                            .items_center()
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.dismiss_keyboard(w, cx);
                                s.alerts.activity.needs_only = needs;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .px(px(14.))
                                    .h(px(32.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(16.))
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .bg(rgb(if selected { TEXT } else { BORDER }))
                                    .text_color(rgb(if selected { BLACK } else { TEXT }))
                                    .child(name),
                            )
                    }))
                    .when(self.alerts.offline, |s| {
                        s.child(
                            div()
                                .flex_1()
                                .text_right()
                                .text_color(rgb(MUTED))
                                .text_size(px(12.))
                                .child("Live updates paused"),
                        )
                    }),
            )
            .when_some(self.notice.clone(), |s, msg| s.child(self.banner(msg, cx)))
            .when_some(account.review(), |s, (label, link)| {
                let link = link.to_owned();
                s.child(
                    div()
                        .id("review-server")
                        .py(px(14.))
                        .text_center()
                        .text_color(rgb(TEXT))
                        .child(label)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(platform) = s.platform {
                                (platform.open)(&link, cx);
                            }
                        })),
                )
            })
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
                        .child(if self.alerts.loading.is_some() {
                            "Loading sessions…"
                        } else if !query.is_empty() {
                            "No matching sessions"
                        } else if activity.needs_only {
                            "No sessions need you"
                        } else {
                            "No sessions available"
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .id("accounts")
                    .aria_label("Accounts and settings")
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.dismiss_keyboard(w, cx);
                        s.page = Page::Accounts;
                        cx.notify();
                    }))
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
                                    .child(account.subtitle()),
                            ),
                    )
                    .child(
                        lucide_icon(LucideIcon::Settings2)
                            .size(px(20.))
                            .color(rgb(TEXT)),
                    ),
            )
    }

    fn session_list(
        &self,
        query: &str,
        switching: bool,
        cx: &mut Context<Self>,
    ) -> (bool, AnyElement) {
        let activity = &self.alerts.activity;
        let rows: Vec<_> = self
            .catalogue
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, v)| {
                (!switching && (!activity.needs_only || activity.needs(&v.id)))
                    || (switching && self.selected.as_ref().is_none_or(|s| s.id != v.id))
            })
            .filter(|(_, v)| {
                query.is_empty()
                    || [
                        &v.title,
                        &v.detail,
                        &v.tool,
                        v.machine.as_ref().unwrap_or(&v.title),
                    ]
                    .iter()
                    .any(|text| text.to_lowercase().contains(query))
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
        .min_h_0()
        .into_any_element();

        (empty, list)
    }
    pub(super) fn switch_session(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() || self.selected.is_none() {
            return;
        }
        self.open_menu(w, cx);
        self.page = Page::Switch;
        self.filter.update(cx, |f, cx| f.clear(cx));
        self.refresh(cx);
        cx.notify();
    }
    pub(super) fn switch_view(&self, cx: &mut Context<Self>) -> Div {
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let (empty, list) = self.session_list(&query, true, cx);
        self.panel("Switch session", Self::close_panel, cx)
            .child(
                div()
                    .p(px(16.))
                    .child(gpui::components::input(&self.filter).w_full()),
            )
            .when(!empty, |d| d.child(list))
            .when(empty, |d| {
                d.child(div().px(px(20.)).child(super::controls::hint(
                    if self.alerts.loading.is_some() {
                        "Loading…"
                    } else {
                        "No other matching sessions."
                    },
                )))
            })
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
        let status = self
            .alerts
            .activity
            .statuses
            .get(&v.id)
            .copied()
            .filter(|s| s.state != ActivityState::Unknown);
        let attention = status.is_some_and(TurnStatus::needs_attention);
        let draft = self.drafts.contains_key(&v.id);
        let label = status
            .map(activity_label)
            .unwrap_or_else(|| tool.to_owned());
        let subtitle = format!("{label}  ·  {machine}");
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
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .min_w_0()
                                    .text_color(rgb(if attention { TEXT } else { MUTED }))
                                    .text_size(px(13.))
                                    .when_some(status, |s, status| {
                                        s.child(
                                            lucide_icon(marker(status))
                                                .size(px(14.))
                                                .color(rgb(if attention { TEXT } else { MUTED })),
                                        )
                                    })
                                    .child(div().min_w_0().truncate().child(subtitle)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(MUTED))
                            .child(if draft {
                                "Draft".into()
                            } else if v.pending_prompts > 0 {
                                format!("{} TODO", v.pending_prompts)
                            } else {
                                last_used(v.last_used_at)
                            }),
                    )
                    .child(
                        div()
                            .size(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(attention, |s| {
                                s.child(div().size(px(8.)).rounded_full().bg(rgb(WHITE)))
                            })
                            .when(!attention, |s| {
                                s.child(
                                    lucide_icon(LucideIcon::ChevronRight)
                                        .size(px(16.))
                                        .color(rgb(0x777777)),
                                )
                            }),
                    ),
            )
            .on_click(cx.listener(move |s, _, w, cx| s.open(v.clone(), w, cx)))
            .into_any_element()
    }
}

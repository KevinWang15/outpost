//! Searchable, virtualized account catalogue and attention filter.
use super::{controls::count_badge, *};
use mobile::{MobileAction, pull_to_refresh, swipe_actions};
use outpost_client::activity::Status as TurnStatus;
use outpost_native_ui::agent_mark::AgentMark;
use outpost_protocol::activity::{ActivityState, BlockedKind};
use web_time::{SystemTime, UNIX_EPOCH};

const REFRESH_TURN: Duration = Duration::from_millis(650);

// The switcher searches every server. Its query and scroll position must
// never change the filtered catalogue that Back will return to.
pub(super) struct List {
    pub filter: Field<InputState>,
    scroll: UniformListScrollHandle,
}

impl List {
    pub fn new(w: &mut Window, cx: &mut Context<Phone>) -> Self {
        let filter = Field::search(field::SEARCH_HINT, cx);
        let scroll = UniformListScrollHandle::new();
        let handle = scroll.clone();
        cx.subscribe_in(
            &filter,
            w,
            move |s, _, event: &InputEvent, w, cx| match event {
                InputEvent::CommittedChange(_) => handle.scroll_to_item(0, ScrollStrategy::Top),
                InputEvent::Submit(_) => s.dismiss_keyboard(w, cx),
                _ => {}
            },
        )
        .detach();
        Self { filter, scroll }
    }

    fn query(&self, cx: &App) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }

    pub fn scroll_to_top(&self) {
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    pub fn reset(&self, cx: &mut Context<Phone>) {
        self.filter.update(cx, |f, cx| f.clear(cx));
        self.scroll_to_top();
    }
}

pub(super) fn activity_label(status: TurnStatus) -> String {
    match (status.state, status.blocked_kind) {
        (ActivityState::Finished, _) => "Turn finished".into(),
        (ActivityState::Waiting, Some(BlockedKind::Question)) => "Needs answer".into(),
        _ => status.label(),
    }
}

pub(super) fn marker(status: TurnStatus) -> LucideIcon {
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

pub(super) fn session_title(session: &SessionChoice) -> &str {
    session
        .machine
        .as_deref()
        .and_then(|machine| session.title.strip_suffix(&format!(" · {machine}")))
        .unwrap_or(&session.title)
}

pub(super) fn agent_tile(session: &SessionChoice, attention: bool) -> Div {
    let mark = AgentMark::get(Some(&session.tool));
    div()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .size(px(46.))
        .flex_shrink_0()
        .rounded(px(15.))
        .bg(rgb(STROKE))
        .child(
            div()
                .size(px(44.))
                .rounded(px(14.))
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(SURFACE))
                .when_some(mark, |s, mark| s.child(mark.icon(25.)))
                .when(mark.is_none(), |s| {
                    s.child(
                        lucide_icon(LucideIcon::SquareTerminal)
                            .size(px(22.))
                            .color(rgb(TEXT)),
                    )
                }),
        )
        .when(attention, |s| {
            s.child(
                div()
                    .absolute()
                    .right(px(-4.))
                    .top(px(-4.))
                    .rounded_full()
                    .size(px(14.))
                    .bg(rgb(BLACK))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(8.)).rounded_full().bg(rgb(WHITE))),
            )
        })
}

impl Phone {
    fn refreshing(&self) -> bool {
        self.servers.refresh_turn.is_some() || self.servers.loading.is_some()
    }

    fn refresh_tapped(&mut self, cx: &mut Context<Self>) {
        if self.refreshing() {
            return;
        }
        // Give even a local refresh one visible turn. Results appear immediately.
        self.servers.refresh_turn = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REFRESH_TURN).await;
            let _ = this.update(cx, |s, cx| {
                s.servers.refresh_turn = None;
                cx.notify();
            });
        }));
        self.refresh(cx);
    }

    fn sessions_header(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .pl(px(18.))
            .pr(px(14.))
            .h(px(76.))
            .child(img(self.logo.0.clone()).size(px(31.)).flex_shrink_0())
            .child(
                div()
                    .ml(px(10.))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(25.))
                    .text_color(rgb(WHITE))
                    .child("Sessions"),
            )
            .child(self.button(
                "alert-settings",
                if self.alerts.activity.preferences.muted {
                    LucideIcon::BellOff
                } else {
                    LucideIcon::Bell
                },
                "Notifications",
                |s, w, cx| {
                    s.dismiss_keyboard(w, cx);
                    s.page = Page::Alerts {
                        from_accounts: false,
                    };
                    cx.notify();
                },
                cx,
            ))
            .child(
                self.icon_button(
                    "refresh",
                    lucide_icon(LucideIcon::RefreshCw)
                        .when(self.refreshing(), |icon| icon.spin_duration(REFRESH_TURN)),
                    "Refresh sessions",
                    |s, _, cx| s.refresh_tapped(cx),
                    cx,
                ),
            )
            .child(
                div()
                    .id("new")
                    .role(Role::Button)
                    .aria_label("New session")
                    .ml(px(4.))
                    .size(px(44.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(WHITE))
                    .active(|d| d.bg(rgb(0xc4c4c4)))
                    .child(
                        lucide_icon(LucideIcon::Plus)
                            .size(px(24.))
                            .color(rgb(BLACK)),
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.begin_creation(w, cx))),
            )
    }

    fn session_filters(&self, total: usize, count: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let activity = &self.alerts.activity;
        div()
            .id("session-filters")
            .role(Role::TabList)
            .aria_label("Session activity")
            .flex()
            .items_center()
            .mx(px(18.))
            .mt(px(12.))
            .mb(px(4.))
            .rounded(px(14.))
            .bg(rgb(SURFACE))
            .p(px(4.))
            .flex_shrink_0()
            .children(
                [(false, "All sessions", total), (true, "Needs you", count)]
                    .into_iter()
                    .map(|(needs, name, total)| {
                        let selected = activity.needs_only == needs;
                        controls::segment(("activity-filter", needs as usize), selected)
                            .role(Role::Tab)
                            .aria_selected(selected)
                            .aria_label(format!("{name}, {total}"))
                            .gap(px(7.))
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name)
                            .child(count_badge(total, needs && total > 0))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.dismiss_keyboard(w, cx);
                                s.catalogue_list.scroll_to_top();
                                if s.alerts.activity.needs_only != needs {
                                    w.haptic_feedback(HapticFeedback::Selection);
                                    s.alerts.activity.needs_only = needs;
                                }
                                cx.notify();
                            }))
                    }),
            )
    }

    pub(super) fn sessions(
        &self,
        width: Pixels,
        height: Pixels,
        typing: bool,
        bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let account = self.account.as_ref().expect("account for list");
        let query = self.catalogue_list.query(cx);
        let (mut rows, needs) = self.matching_sessions(&query, false);
        let total = rows.len();
        if self.alerts.activity.needs_only {
            rows.retain(|&i| self.alerts.activity.needs(&self.catalogue.sessions[i].id));
        }
        let empty = rows.is_empty();
        let compact = height < px(400.);
        // Keep the field under the finger when a long press opens the keyboard.
        let collapse_header = typing && compact;
        // Use the extra width on a rotated phone for navigation, so the
        // catalogue can use the full height even with the keyboard open.
        let split = width >= px(600.) && width > height;
        let navigation = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .when(!collapse_header, |d| d.child(self.sessions_header(cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .mx(px(18.))
                    .flex_shrink_0()
                    .when(collapse_header, |d| d.my(px(8.)))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(self.catalogue_list.filter.view(cx)),
                    )
                    .when(
                        !typing
                            && self.servers.scope.is_none()
                            && (self.servers.machines.len() > 1
                                || self.catalogue.targets.len() > 1),
                        |d| {
                            d.child(self.button(
                                "scope",
                                LucideIcon::ListFilter,
                                "Filter by server or machine",
                                Self::choose_scope,
                                cx,
                            ))
                        },
                    )
                    .when(typing, |d| {
                        d.child(self.button(
                            "dismiss-search",
                            LucideIcon::KeyboardOff,
                            "Dismiss keyboard",
                            |s, w, cx| s.dismiss_keyboard(w, cx),
                            cx,
                        ))
                    }),
            )
            .when(!collapse_header || (split && height >= px(132.)), |d| {
                d.child(self.session_filters(total, needs, cx))
            })
            .when(!collapse_header || (split && height >= px(176.)), |d| {
                d.when_some(self.servers.scope.as_ref(), |d, scope| {
                    d.child(self.scope_bar(scope, cx))
                })
            });
        let results = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(self.alerts.offline, |d| {
                d.child(
                    div()
                        .text_center()
                        .py(px(6.))
                        .text_color(rgb(MUTED))
                        .text_size(px(13.))
                        .child("Live updates paused"),
                )
            })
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
            .child(
                pull_to_refresh(
                    "refresh-sessions",
                    self.refreshing(),
                    cx.listener(|s, _, _, cx| s.refresh_tapped(cx)),
                )
                .flex_1()
                .min_h_0()
                .when(!empty, |s| {
                    s.child(self.session_list(rows, &self.catalogue_list.scroll, cx))
                })
                .when(empty, |s| {
                    s.child(self.empty_sessions(!query.is_empty(), total, compact, cx))
                }),
            );
        let root = div().size_full().flex();
        if split {
            root.child(
                navigation
                    .w(px(320.))
                    .border_r_1()
                    .border_color(rgb(BORDER))
                    .child(div().flex_1())
                    .when(!typing, |s| {
                        s.child(self.account_bar(account, px(320.), bottom, cx))
                    }),
            )
            .child(results.pb(bottom))
        } else {
            root.flex_col()
                .child(navigation)
                .child(results)
                .when(!typing, |s| {
                    s.child(self.account_bar(account, width, bottom, cx))
                })
        }
    }

    fn account_bar(
        &self,
        account: &Account,
        width: Pixels,
        bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings = |s: &mut Self, w: &mut Window, cx: &mut Context<Self>| {
            s.dismiss_keyboard(w, cx);
            s.page = Page::Accounts;
            cx.notify();
        };
        let subtitle = account.subtitle();
        let detail = subtitle.strip_prefix("https://").unwrap_or(&subtitle);
        let identity = div()
            .id("accounts")
            .role(Role::Button)
            .aria_label(format!("Accounts, {}, {subtitle}", account.name()))
            .on_click(cx.listener(move |s, _, w, cx| settings(s, w, cx)))
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(56.))
            .flex_1()
            .min_w_0()
            .rounded(px(12.))
            .px(px(8.))
            .active(|d| d.bg(rgb(BORDER)))
            .when(width >= px(380.), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(36.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(rgb(BORDER))
                        .child(lucide_icon(LucideIcon::Server).size(px(18.))),
                )
            })
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(account.name().to_owned()),
                    )
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .text_size(px(13.))
                            .truncate()
                            .child(detail.to_owned()),
                    ),
            );
        let shortcut = |id,
                        icon,
                        label: &'static str,
                        action: fn(&mut Self, &mut Window, &mut Context<Self>),
                        cx: &mut Context<Self>| {
            self.button(id, icon, label, action, cx)
                .w(px(56.))
                .h(px(56.))
                .flex_col()
                .gap(px(4.))
                .text_size(px(12.))
                .text_color(rgb(TEXT))
                .child(label)
        };
        div()
            .flex()
            .items_center()
            .border_t_1()
            .border_color(rgb(BORDER))
            .px(px(10.))
            .pt(px(8.))
            .pb(bottom.max(px(9.)))
            .flex_shrink_0()
            .bg(rgb(PANEL))
            .child(identity)
            .child(shortcut(
                "chat",
                LucideIcon::MessagesSquare,
                "Chat",
                Self::open_chat,
                cx,
            ))
            .child(
                shortcut(
                    "history",
                    LucideIcon::BookSearch,
                    "History",
                    Self::open_history,
                    cx,
                )
                .aria_label("History Search"),
            )
            .child(shortcut(
                "settings",
                LucideIcon::Settings,
                "Settings",
                settings,
                cx,
            ))
    }

    fn empty_sessions(
        &self,
        searching: bool,
        matches: usize,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let needs = self.alerts.activity.needs_only;
        let no_matches = searching && matches == 0;
        let loading = self.servers.loading.is_some();
        let (icon, title) = if loading {
            (LucideIcon::LoaderCircle, "Loading sessions…")
        } else if no_matches {
            (LucideIcon::Search, "No matching sessions")
        } else if searching {
            (LucideIcon::CircleCheck, "No matches need attention")
        } else if needs {
            (LucideIcon::CircleCheck, "You’re all caught up")
        } else {
            (LucideIcon::SquareTerminal, "No sessions yet")
        };
        let can_create = !self.catalogue.targets.is_empty();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .overflow_hidden()
            .when(!compact, |s| {
                s.child(
                    div()
                        .size(px(60.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(20.))
                        .bg(rgb(SURFACE))
                        .border_1()
                        .border_color(rgb(STROKE))
                        .child(
                            lucide_icon(icon)
                                .size(px(28.))
                                .color(rgb(TEXT))
                                .when(loading, |i| i.spin()),
                        ),
                )
            })
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .when(
                !loading && !compact && (searching || needs || can_create),
                |s| {
                    let label = if no_matches {
                        "Clear search"
                    } else if searching {
                        "Show all matches"
                    } else if needs {
                        "Show all sessions"
                    } else {
                        "New session"
                    };
                    s.child(
                        controls::action("empty-action", label, true)
                            .h(px(44.))
                            .px(px(20.))
                            .text_size(px(15.))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if no_matches {
                                    s.catalogue_list.reset(cx);
                                } else if needs {
                                    s.alerts.activity.needs_only = false;
                                    s.catalogue_list.scroll_to_top();
                                } else {
                                    s.begin_creation(w, cx);
                                }
                                cx.notify();
                            })),
                    )
                },
            )
    }

    fn matching_sessions(&self, query: &str, switching: bool) -> (Vec<usize>, usize) {
        let activity = &self.alerts.activity;
        let mut rows = Vec::new();
        let mut needs = 0;
        for (index, v) in self.catalogue.sessions.iter().enumerate() {
            if switching {
                if self.selected.as_ref().is_some_and(|s| s.id == v.id) {
                    continue;
                }
            } else if !self.in_scope(v) {
                continue;
            }
            if !query.is_empty() && !self.matches_session(v, query) {
                continue;
            }
            rows.push(index);
            if !switching && activity.needs(&v.id) {
                needs += 1;
            }
        }
        if switching || (query.is_empty() && !activity.needs_only) {
            rows.sort_by_key(|i| {
                self.recent
                    .keys
                    .iter()
                    .position(|k| k == &self.catalogue.sessions[*i].id)
                    .unwrap_or(usize::MAX)
            });
        }
        (rows, needs)
    }

    fn matches_session(&self, v: &SessionChoice, query: &str) -> bool {
        let matches = |text: &str| text.to_lowercase().contains(query);
        matches(&v.title)
            || matches(&v.detail)
            || matches(&v.tool)
            || v.machine.as_deref().is_some_and(matches)
            || matches(&v.session.server)
            || self.owner(v).is_some_and(|a| matches(a.name()))
    }

    fn session_list(
        &self,
        rows: Vec<usize>,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        uniform_list(
            "sessions-list",
            rows.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|i| {
                        s.catalogue
                            .sessions
                            .get(rows[i])
                            .map(|v| s.row(v.clone(), cx))
                    })
                    .collect()
            }),
        )
        .track_scroll(scroll)
        .flex_1()
        .min_h_0()
    }

    pub(super) fn switch_session(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.parent.is_some() {
            return;
        }
        if self.job.is_some() || self.selected.is_none() {
            return;
        }
        self.open_menu(w, cx);
        self.page = Page::Switch;
        self.switcher.reset(cx);
        self.refresh(cx);
        cx.notify();
    }
    pub(super) fn switch_view(&self, keyboard_visible: bool, cx: &mut Context<Self>) -> Div {
        let query = self.switcher.query(cx);
        let (rows, _) = self.matching_sessions(&query, true);
        let empty = rows.is_empty();
        self.input_panel(
            if self.page == Page::Split {
                "Open alongside"
            } else {
                "Switch session"
            },
            keyboard_visible,
            cx,
        )
        .child(div().p(px(16.)).child(self.switcher.filter.view(cx)))
        .when(!empty, |d| {
            d.child(self.session_list(rows, &self.switcher.scroll, cx))
        })
        .when(empty, |d| {
            d.child(div().px(px(20.)).child(super::controls::hint(
                if self.servers.loading.is_some() {
                    "Loading…"
                } else {
                    "No other matching sessions."
                },
            )))
        })
    }

    fn row(&self, v: SessionChoice, cx: &mut Context<Self>) -> AnyElement {
        let mut machine = v.machine.clone().unwrap_or_default();
        if self.servers.machines.len() > 1
            && let Some(a) = self.owner(&v)
        {
            let name = if a.is_gateway() {
                a.name()
            } else {
                a.server().split_once("://").map_or(a.server(), |(_, h)| h)
            };
            machine = format!("{name} · {machine}");
        }
        let title = session_title(&v).to_owned();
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
        let stamp = last_used(v.last_used_at);
        let status_color = if attention { TEXT } else { MUTED };
        let name = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(17.))
                    .text_color(rgb(WHITE))
                    .child(title.clone()),
            )
            .when(!stamp.is_empty() && !draft && v.pending_prompts == 0, |s| {
                s.child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(stamp))
            })
            .when(draft || v.pending_prompts > 0, |s| {
                s.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .flex_shrink_0()
                        .px(px(8.))
                        .h(px(23.))
                        .rounded(px(7.))
                        .bg(rgb(BORDER))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(
                            lucide_icon(if draft {
                                LucideIcon::Pencil
                            } else {
                                LucideIcon::ListTodo
                            })
                            .size(px(14.))
                            .color(rgb(TEXT)),
                        )
                        .child(if draft {
                            "Draft".to_string()
                        } else {
                            format!("{} TODO", v.pending_prompts)
                        }),
                )
            });
        let description = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_color(rgb(status_color))
            .text_size(px(13.))
            .when_some(status, |s, status| {
                s.child(
                    lucide_icon(marker(status))
                        .size(px(15.))
                        .color(rgb(status_color))
                        .when(status.state == ActivityState::Working, |icon| icon.spin()),
                )
            })
            .child(div().flex_shrink_0().child(label.clone()))
            .when(!machine.is_empty(), |s| {
                s.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(MUTED))
                        .child(format!("·  {machine}")),
                )
            });
        // The live catalogue reorders as activity arrives. Key a revealed
        // action by session so it can never move to a different conversation.
        let id = v.id.clone();
        let compose = v.clone();
        let row = div()
            .id("session")
            .role(Role::Button)
            .bg(rgb(BLACK))
            .aria_label(format!("{title}, {label}, {machine}"))
            .w_full()
            .h(px(80.))
            .px(px(18.))
            .gap(px(14.))
            .flex()
            .items_center()
            .cursor_pointer()
            .active(|s| s.bg(rgb(BORDER)))
            .child(agent_tile(&v, attention))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .gap(px(5.))
                    .child(name)
                    .child(description),
            )
            .on_click(cx.listener(move |s, _, w, cx| s.open(v.clone(), w, cx)));
        if self.page == Page::Split {
            return row.into_any_element();
        }
        swipe_actions(id)
            .group(&self.session_actions)
            .trailing(MobileAction::new(
                "Compose",
                LucideIcon::SquarePen,
                cx.listener(move |s, _, w, cx| {
                    s.open(compose.clone(), w, cx);
                    s.compose(w, cx);
                }),
            ))
            .child(row)
            .into_any_element()
    }
}

use super::*;
use outpost_client::workspace::machine_link;
use crate::service::accounts::{LOCAL_SERVER_ORIGIN, is_local_server_origin};

impl Workspace {
    pub(super) fn panel(&self, page: Page, cx: &mut Context<Self>) -> AnyElement {
        let mut content = col()
            .w_full()
            .max_w(px(680.))
            .mx_auto()
            .gap(px(11.))
            .py(px(55.));
        // Manage proxies / providers return to the session form they came from.
        let back = if page == Page::Proxies || page == Page::Providers {
            Some(if self.form.editing.is_some() {
                "Back to Edit session"
            } else {
                "Back to New session"
            })
        } else {
            (!self.tabs.is_empty()).then_some("Back to terminal")
        };
        if let Some(back) = back {
            content = content.child(
                row().child(
                    div()
                        .id("back-to-terminal")
                        .role(gpui::accesskit::Role::Button)
                        .focusable()
                        .tab_stop(true)
                        .focus_visible(|s| s.bg(rgb(0x242424)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .py(px(4.))
                        .px(px(6.))
                        .ml(px(-6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(rgb(MUTED))
                        .hover(|s| s.bg(rgb(0x1a1a1a)).text_color(rgb(0xffffff)))
                        .on_click(cx.listener(|s, _, w, cx| {
                            if s.page == Page::Proxies {
                                s.close_proxies(w, cx)
                            } else if s.page == Page::Providers {
                                s.close_providers(w, cx)
                            } else {
                                s.show(Page::Terminal, w, cx)
                            }
                        }))
                        .child(lucide_icon(LucideIcon::ArrowLeft).size(px(14.)))
                        .child(back)
                        .child(kbd("Esc").ml(px(4.)).bg(rgb(0x161616))),
                ),
            );
        }
        match page {
            Page::Home => {
                content = content.child(self.home_view(cx));
            }
            Page::Settings => {
                content = content.child(self.settings_view(cx));
            }
            Page::Choose | Page::Switch => {}
            Page::SessionForm => {
                content = content.child(self.session_form_view(cx));
            }
            Page::Proxies => {
                content = content.child(self.proxies_view(cx));
            }
            Page::Providers => {
                content = content.child(self.providers_view(cx));
            }
            Page::Compose => {}
            Page::Terminal => {}
        }
        div()
            .id("page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(self.form.reveal.page())
            .px(px(32.))
            .child(content)
            .into_any_element()
    }

    pub(super) fn startup_cloak_view(&self) -> AnyElement {
        col()
            .size_full()
            .bg(rgb(BG))
            .items_center()
            .justify_center()
            .when(self.startup_hint, |c| {
                c.gap(px(10.))
                    .child(img(self.logo.clone()).size(px(28.)).opacity(0.4))
                    .child(text("Starting…", 12., 0x6e6e6e))
            })
            .into_any_element()
    }
}

const CARD: u32 = 0x121212;
const CARD_BORDER: u32 = 0x232323;
const ROW_HOVER: u32 = 0x1a1a1a;
const FAINT: u32 = 0x7c7c7c;
const STRONG: u32 = 0xf2f2f2;

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.)
}

/// How long ago an epoch-millisecond time was, briefly: "5m ago".
fn ago(ms: f64) -> Option<String> {
    if ms <= 0. {
        return None;
    }
    let minutes = ((now_ms() - ms) / 60_000.).max(0.) as u64;
    Some(match minutes {
        0 => "just now".into(),
        1..=59 => format!("{minutes}m ago"),
        60..=1439 => format!("{}h ago", minutes / 60),
        1440..=10079 => format!("{}d ago", minutes / 1440),
        _ => format!("{}w ago", minutes / 10080),
    })
}

fn activity_tooltip(ms: f64, is_activity: bool) -> Option<String> {
    if ms <= 0. {
        return None;
    }
    let dt = chrono::DateTime::from_timestamp_millis(ms as i64)?.with_timezone(&chrono::Local);
    let label = if is_activity {
        "Last activity"
    } else {
        "Last opened"
    };
    let same_day = dt.date_naive() == chrono::Local::now().date_naive();
    let stamp = if same_day {
        dt.format("%H:%M").to_string()
    } else {
        dt.format("%b %-d, %H:%M").to_string()
    };
    Some(format!("{label} · {stamp}"))
}

fn heading(label: &str) -> Div {
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(FAINT))
        .child(label.to_uppercase())
}

fn list_card() -> Div {
    col()
        .w_full()
        .rounded(px(10.))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(CARD_BORDER))
        .overflow_hidden()
}

fn status_dot(color: u32) -> Div {
    div().flex_none().size(px(7.)).rounded_full().bg(rgb(color))
}

/// A focusable row or tile that runs `action` on click.
fn pressable(
    id: impl Into<ElementId>,
    cx: &Context<Workspace>,
    action: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(gpui::accesskit::Role::Button)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .on_click(cx.listener(move |s, _, w, cx| action(s, w, cx)))
}

/// A quick action: what it opens, in a sentence, and its shortcut.
#[allow(clippy::too_many_arguments)]
fn tile(
    id: &'static str,
    symbol: LucideIcon,
    title: &'static str,
    detail: &'static str,
    shortcut: Option<&'static str>,
    cx: &Context<Workspace>,
    action: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Stateful<Div> {
    pressable(id, cx, action)
        .flex_1()
        .min_w(px(160.))
        .p(px(14.))
        .rounded(px(10.))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(CARD_BORDER))
        .hover(|s| s.bg(rgb(ROW_HOVER)).border_color(rgb(0x3a3a3a)))
        .focus_visible(|s| s.border_color(rgb(0x8a8a8a)))
        .child(
            col()
                .gap(px(12.))
                .child(
                    row()
                        .justify_between()
                        .child(
                            div()
                                .size(px(30.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(8.))
                                .bg(rgb(0x202020))
                                .border_1()
                                .border_color(rgb(0x2c2c2c))
                                .child(lucide_icon(symbol).size(px(15.)).text_color(rgb(TEXT))),
                        )
                        .children(shortcut.map(|k| kbd(k).bg(rgb(0x161616)))),
                )
                .child(
                    col()
                        .gap(px(3.))
                        .child(text(title, 13.5, STRONG).font_weight(FontWeight::MEDIUM))
                        .child(text(detail, 12., MUTED)),
                ),
        )
}

/// A quiet action at the end of a section's heading.
impl Workspace {
    /// The recent sessions the filter lets through, and the filter in effect: one
    /// whose server or machine has left the list shows everything again.
    fn visible_recent<'a>(&self, all: &'a [Value]) -> (Vec<&'a Value>, Option<RecentFilter>) {
        let filter = self
            .recent_filter
            .clone()
            .filter(|filter| all.iter().any(|item| recent_matches(filter, &recent_place(item))));
        let shown = all
            .iter()
            .filter(|item| filter.as_ref().is_none_or(|f| recent_matches(f, &recent_place(item))))
            .collect();
        (shown, filter)
    }

    /// The rows Recent sessions shows: name, machine and server.
    #[cfg(feature = "ui-tests")]
    pub(super) fn recent_rows_for_test(&self) -> Vec<String> {
        let all = items(&self.accounts["recent"]);
        self.visible_recent(all)
            .0
            .into_iter()
            .map(|item| {
                let raw_title = strval(item, "title");
                let (server, machine) = recent_place(item);
                let mut parts = vec![picker::split_session_title(&raw_title).0.to_owned()];
                parts.extend(machine);
                parts.push(self.server_label(&server).to_owned());
                parts.join(" · ")
            })
            .collect()
    }
}

/// A recent session's server, and its machine: recorded with it, or from its
/// title ("name · machine") for sessions remembered before machines were.
fn recent_place(item: &Value) -> (String, Option<String>) {
    let raw_title = strval(item, "title");
    let machine = item["machine"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| picker::split_session_title(&raw_title).1.map(str::to_owned));
    (strval(item, "server"), machine)
}

/// Whether a recent session, by its server and machine, passes a filter.
fn recent_matches(filter: &RecentFilter, (server, machine): &(String, Option<String>)) -> bool {
    match filter {
        RecentFilter::Server(only) => server == only,
        RecentFilter::Machine {
            server: only,
            machine: name,
        } => server == only && machine.as_deref() == Some(name.as_str()),
    }
}

impl Workspace {
    /// "Filter by": all sessions, one server, or one machine.
    fn recent_filter_menu(
        &self,
        all: &[Value],
        current: Option<&RecentFilter>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let open = self.overlay == Some(OverlayMenu::RecentFilter);
        let mut servers: Vec<String> = Vec::new();
        let mut machines: Vec<(String, String)> = Vec::new();
        for item in all {
            let (server, machine) = recent_place(item);
            if let Some(machine) = machine
                && !machines.contains(&(server.clone(), machine.clone()))
            {
                machines.push((server.clone(), machine));
            }
            if !servers.contains(&server) {
                servers.push(server);
            }
        }
        let label = match current {
            None => "Filter by".to_owned(),
            Some(RecentFilter::Server(server)) => self.server_label(server).to_owned(),
            Some(RecentFilter::Machine { machine, .. }) => machine.clone(),
        };
        let choose = |filter: Option<RecentFilter>| {
            cx.listener(move |s, _: &ClickEvent, _, cx| {
                s.recent_filter = filter.clone();
                s.overlay = None;
                cx.notify();
            })
        };
        let mut entries = vec![MenuEntry::checkbox_item(
            "All sessions",
            current.is_none(),
            choose(None),
        )];
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Label("Servers".into()));
        for server in &servers {
            let filter = RecentFilter::Server(server.clone());
            entries.push(MenuEntry::checkbox_item(
                self.server_label(server).to_owned(),
                current == Some(&filter),
                choose(Some(filter)),
            ));
        }
        if !machines.is_empty() {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Label("Machines".into()));
            for (server, machine) in &machines {
                let filter = RecentFilter::Machine {
                    server: server.clone(),
                    machine: machine.clone(),
                };
                // A machine's server tells apart machines of the same name.
                let name = if servers.len() > 1 {
                    format!("{machine} · {}", self.server_label(server))
                } else {
                    machine.clone()
                };
                entries.push(MenuEntry::checkbox_item(
                    name,
                    current == Some(&filter),
                    choose(Some(filter)),
                ));
            }
        }
        let trigger = div()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, _: &MouseDownEvent, _, cx| {
                    s.overlay = (!open).then_some(OverlayMenu::RecentFilter);
                    cx.notify();
                }),
            )
            .child(
                row()
                    .id("home-recent-filter")
                    .gap(px(5.))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(rgb(if open || current.is_some() { TEXT } else { FAINT }))
                    .when(open, |r| r.bg(rgb(ROW_HOVER)))
                    .hover(|s| s.text_color(rgb(TEXT)).bg(rgb(ROW_HOVER)))
                    .child(lucide_icon(LucideIcon::ListFilter).size(px(12.)))
                    .child(label)
                    .child(lucide_icon(LucideIcon::ChevronDown).size(px(11.))),
            );
        dropdown_menu("home-recent-filter-menu", open)
            .trigger(trigger)
            .min_width(px(200.))
            .max_width(px(320.))
            .max_height(px(360.))
            .on_close(cx.listener(|s, _, _, cx| {
                if s.overlay == Some(OverlayMenu::RecentFilter) {
                    s.overlay = None;
                    cx.notify();
                }
            }))
            .entries(entries)
            .into_any_element()
    }
}

fn header_link(
    id: &'static str,
    label: &'static str,
    symbol: Option<LucideIcon>,
    cx: &Context<Workspace>,
    action: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Stateful<Div> {
    pressable(id, cx, action)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .px(px(6.))
        .py(px(2.))
        .mr(px(-6.))
        .rounded(px(5.))
        .text_size(px(12.))
        .text_color(rgb(FAINT))
        .hover(|s| s.text_color(rgb(TEXT)).bg(rgb(ROW_HOVER)))
        .focus_visible(|s| s.text_color(rgb(TEXT)).bg(rgb(ROW_HOVER)))
        .children(symbol.map(|s| lucide_icon(s).size(px(12.))))
        .child(label)
}

/// A compact bordered button for a row's actions.
fn small_button(
    id: impl Into<ElementId>,
    label: &'static str,
    symbol: Option<(LucideIcon, bool)>,
    cx: &Context<Workspace>,
    action: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Stateful<Div> {
    let glyph = symbol.map(|(s, _)| lucide_icon(s).size(px(12.5)));
    let trailing = symbol.is_some_and(|(_, trailing)| trailing);
    let inner = match glyph {
        Some(g) if trailing => row().gap(px(5.)).child(label).child(g),
        Some(g) => row().gap(px(5.)).child(g).child(label),
        None => row().child(label),
    };
    button(id, false, cx, action)
        .py(px(5.))
        .px(px(10.))
        .rounded(px(6.))
        .text_size(px(12.5))
        .child(inner)
}

impl Workspace {
    pub(super) fn home_view(&self, cx: &mut Context<Self>) -> Div {
        let mac = cfg!(target_os = "macos");
        let accounts = items(&self.accounts["accounts"]);
        let signed_in = !accounts.is_empty();
        let can_create = !self.creatable_accounts().is_empty();

        let header = row()
            .gap(px(14.))
            .child(img(self.logo.clone()).size(px(40.)).flex_none())
            .child(
                col()
                    .gap(px(2.))
                    .child(text("Outpost", 22., 0xfafafa).font_weight(FontWeight::SEMIBOLD))
                    .child(text(
                        "Open a local shell, or pick up a session on one of your machines.",
                        13.,
                        MUTED,
                    )),
            );

        let mut tiles = row().flex_wrap().gap(px(10.)).items_stretch().child(tile(
            "home-local",
            LucideIcon::SquareTerminal,
            "Local terminal",
            "A shell on this computer",
            Some(if mac { "⌘T" } else { "Ctrl+Shift+T" }),
            cx,
            |s, w, cx| s.open_local(OpenTarget::NewTab, None, w, cx),
        ));
        if signed_in {
            tiles = tiles.child(tile(
                "home-find",
                LucideIcon::Search,
                "Open a session",
                "Find any session on your servers",
                Some(if mac { "⇧⌘O" } else { "Ctrl+Shift+O" }),
                cx,
                |s, w, cx| s.open_sessions(w, cx),
            ));
        } else {
            tiles = tiles.child(tile(
                "home-connect",
                LucideIcon::Server,
                "Outpost sessions",
                "Connect a server to open them here",
                None,
                cx,
                |s, w, cx| s.address.read(cx).focus_handle(cx).focus(w, cx),
            ));
        }
        if can_create {
            tiles = tiles.child(tile(
                "home-new",
                LucideIcon::Plus,
                "New session",
                "Start a coding tool on a machine",
                None,
                cx,
                |s, w, cx| s.open_create_session(w, cx),
            ));
        }

        let mut view = col().gap(px(28.)).child(header).child(tiles);
        if signed_in && !items(&self.accounts["health"]["notices"]).is_empty() {
            view = view.child(self.health_notices_view(cx));
        }
        if signed_in || !items(&self.accounts["recent"]).is_empty() {
            view = view.child(self.recent_view(cx));
        }
        if signed_in {
            view = view.child(self.servers_view(cx));
        }
        if self.can_add_local_server() {
            view = view.child(self.local_server_view(cx));
        } else if self.is_starting_local_server() && !self.has_local_server_entry() {
            view = view.child(self.local_server_starting_view());
        }
        view.child(self.connect_view(signed_in, cx))
    }

    fn has_local_server_entry(&self) -> bool {
        items(&self.accounts["accounts"])
            .iter()
            .chain(items(&self.accounts["signIns"]))
            .any(|entry| entry["origin"].as_str().is_some_and(is_local_server_origin))
    }

    pub(super) fn can_add_local_server(&self) -> bool {
        self.accounts["localServerRunning"] == true && !self.has_local_server_entry()
    }

    pub(super) fn is_starting_local_server(&self) -> bool {
        self.accounts["localServerStarting"] == true && self.accounts["localServerRunning"] != true
    }

    fn local_server_starting_view(&self) -> Div {
        col().gap(px(10.)).child(heading("Add local server")).child(
            list_card().p(px(16.)).child(
                row()
                    .gap(px(10.))
                    .child(lucide_icon(LucideIcon::LoaderCircle).size(px(14.)).text_color(rgb(MUTED)).spin())
                    .child(text("Starting local Outpost server at 127.0.0.1:6620…", 12.5, MUTED)),
            ),
        )
    }

    fn local_server_view(&self, cx: &Context<Self>) -> Div {
        col().gap(px(10.)).child(heading("Add local server")).child(
            list_card().p(px(16.)).child(
                row().flex_wrap().justify_between()
                    .child(text("A local Outpost server is running at 127.0.0.1:6620.", 12.5, MUTED))
                    .child(control_with_icon("Add server", LucideIcon::ExternalLink, true, true, cx, |s, _, _| {
                        s.call(json!({"op":"login","origin":LOCAL_SERVER_ORIGIN}));
                    })),
            ),
        )
    }

    fn health_notices_view(&self, cx: &Context<Self>) -> Div {
        let notices = items(&self.accounts["health"]["notices"]);
        let attention_count = self.accounts["health"]["attentionCount"]
            .as_u64()
            .unwrap_or(0);
        let has_error = notices.iter().any(|n| n["severity"] == "error");
        let multi_server = items(&self.accounts["accounts"]).len() > 1;
        let section_title = if attention_count > 0 {
            "Needs attention"
        } else {
            "Machine & index status"
        };
        let header = row()
            .justify_between()
            .child(heading(section_title))
            .child(header_link(
                "home-health-refresh",
                "Refresh",
                Some(LucideIcon::RefreshCw),
                cx,
                |s, _, _| s.call(json!({"op":"refresh"})),
            ));
        let border_color = if has_error {
            0x5c2626
        } else if attention_count > 0 {
            0x4d3a1a
        } else {
            CARD_BORDER
        };
        let mut list = list_card().border_color(rgb(border_color));
        for (index, notice) in notices.iter().enumerate() {
            if index > 0 {
                list = list.child(card_divider());
            }
            let id = strval(notice, "id");
            let origin = strval(notice, "origin");
            let kind = strval(notice, "kind");
            let severity = strval(notice, "severity");
            let title = strval(notice, "title");
            let summary = strval(notice, "summary");
            let detail = notice["detail"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    if s.chars().count() > 180 {
                        format!("{}…", s.chars().take(180).collect::<String>())
                    } else {
                        s.to_owned()
                    }
                });
            let target_id = notice["targetId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let can_use_mirror = notice["canUseMirror"] == true;
            let can_dismiss_installs = notice["canDismissInstalls"] == true;

            let leading: AnyElement = match severity.as_str() {
                "error" => lucide_icon(LucideIcon::CircleExclamationPoint)
                    .size(px(14.))
                    .text_color(rgb(0xf85149))
                    .flex_none()
                    .mt(px(2.))
                    .into_any_element(),
                "warning" => lucide_icon(LucideIcon::CircleExclamationPoint)
                    .size(px(14.))
                    .text_color(rgb(0xe3b341))
                    .flex_none()
                    .mt(px(2.))
                    .into_any_element(),
                _ => lucide_icon(LucideIcon::LoaderCircle)
                    .size(px(14.))
                    .text_color(rgb(MUTED))
                    .flex_none()
                    .mt(px(2.))
                    .spin()
                    .into_any_element(),
            };

            let mut title_row = row()
                .flex_wrap()
                .gap(px(6.))
                .child(text(title, 13., STRONG).font_weight(FontWeight::MEDIUM));
            if multi_server {
                title_row = title_row.child(text(
                    format!("· {}", self.server_label(&origin)),
                    11.5,
                    FAINT,
                ));
            }

            let mut actions = row().flex_wrap().gap(px(6.)).mt(px(4.));
            match kind.as_str() {
                "history-embedding" => {
                    let retry_origin = origin.clone();
                    actions = actions.child(small_button(
                        SharedString::from(format!("health:retry:{id}")),
                        "Retry download",
                        Some((LucideIcon::RefreshCw, false)),
                        cx,
                        move |s, _, _| {
                            s.call(json!({"op": "historyRetry", "origin": retry_origin}));
                        },
                    ));
                    if can_use_mirror {
                        let mirror_origin = origin.clone();
                        actions = actions.child(small_button(
                            SharedString::from(format!("health:mirror:{id}")),
                            "Use mirror & retry",
                            Some((LucideIcon::Globe, false)),
                            cx,
                            move |s, _, _| {
                                s.call(json!({"op": "historyUseMirror", "origin": mirror_origin}));
                            },
                        ));
                    }
                    let web_url = origin.clone();
                    actions = actions.child(small_button(
                        SharedString::from(format!("health:web:{id}")),
                        "Open web settings",
                        Some((LucideIcon::ExternalLink, true)),
                        cx,
                        move |_, _, cx| cx.open_url(&web_url),
                    ));
                }
                "history-machine" => {
                    let refresh_origin = origin.clone();
                    actions = actions.child(small_button(
                        SharedString::from(format!("health:hrefresh:{id}")),
                        "Refresh index",
                        Some((LucideIcon::RefreshCw, false)),
                        cx,
                        move |s, _, _| {
                            s.call(json!({"op": "historyRefresh", "origin": refresh_origin}));
                        },
                    ));
                    if let Some(tid) = target_id.clone() {
                        let url = machine_link(&origin, Some(&tid));
                        actions = actions.child(small_button(
                            SharedString::from(format!("health:machine:{id}")),
                            "Open machine",
                            Some((LucideIcon::ExternalLink, true)),
                            cx,
                            move |_, _, cx| cx.open_url(&url),
                        ));
                    }
                }
                "machine-install" if can_dismiss_installs => {
                    if let Some(tid) = target_id.clone() {
                        let dismiss_origin = origin.clone();
                        let dismiss_target = tid.clone();
                        actions = actions.child(small_button(
                            SharedString::from(format!("health:dismiss:{id}")),
                            "Dismiss",
                            Some((LucideIcon::X, false)),
                            cx,
                            move |s, _, _| {
                                s.call(json!({
                                    "op": "dismissInstallations",
                                    "origin": dismiss_origin,
                                    "target": dismiss_target,
                                }));
                            },
                        ));
                        let url = machine_link(&origin, Some(&tid));
                        actions = actions.child(small_button(
                            SharedString::from(format!("health:machine:{id}")),
                            "View log on web",
                            Some((LucideIcon::ExternalLink, true)),
                            cx,
                            move |_, _, cx| cx.open_url(&url),
                        ));
                    }
                }
                _ => {
                    let (label, url) = match target_id {
                        Some(tid) => ("Open machine", machine_link(&origin, Some(&tid))),
                        None => ("Open web", origin.clone()),
                    };
                    actions = actions.child(small_button(
                        SharedString::from(format!("health:open:{id}")),
                        label,
                        Some((LucideIcon::ExternalLink, true)),
                        cx,
                        move |_, _, cx| cx.open_url(&url),
                    ));
                }
            }

            let mut body = col()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(title_row)
                .child(text(summary, 12., 0xb8b8b8));
            if let Some(detail) = detail {
                body = body.child(
                    div()
                        .font_family(crate::terminal::FAMILY)
                        .text_size(px(11.))
                        .text_color(rgb(FAINT))
                        .child(detail),
                );
            }
            body = body.child(actions);

            list = list.child(
                row()
                    .items_start()
                    .gap(px(10.))
                    .px(px(14.))
                    .py(px(12.))
                    .child(leading)
                    .child(body),
            );
        }
        col().gap(px(10.)).child(header).child(list)
    }

    fn recent_view(&self, cx: &mut Context<Self>) -> Div {
        let all = items(&self.accounts["recent"]);
        let (recent, filter) = self.visible_recent(all);
        let mut header = row().justify_between().child(heading("Recent sessions"));
        if !all.is_empty() {
            header = header.child(
                row()
                    .gap(px(4.))
                    .child(self.recent_filter_menu(all, filter.as_ref(), cx))
                    .child(header_link(
                        "home-clear-recent",
                        "Clear",
                        None,
                        cx,
                        |s, _, _| s.call(json!({"op":"forget"})),
                    )),
            );
        }
        let mut list = list_card();
        if recent.is_empty() {
            list = list.child(
                col()
                    .items_center()
                    .gap(px(6.))
                    .py(px(26.))
                    .px(px(20.))
                    .child(lucide_icon(LucideIcon::Clock).size(px(18.)).text_color(rgb(FAINT)))
                    .child(text("No recent sessions yet", 13., TEXT))
                    .child(text(
                        "Sessions you open from a server show up here. Local terminals aren't saved.",
                        12.,
                        MUTED,
                    )),
            );
        }
        for (index, item) in recent.iter().copied().enumerate() {
            let id = strval(item, "id");
            let raw_title = strval(item, "title");
            let (name, _) = picker::split_session_title(&raw_title);
            let (server, machine) = recent_place(item);
            // Where the session runs, quietly: its machine and its server.
            let location = machine
                .iter()
                .map(String::as_str)
                .chain([self.server_label(&server)])
                .collect::<Vec<_>>()
                .join(" · ");
            let mark = AgentMark::get(item["tool"].as_str());
            let open = self.open_pane_for_session(item, cx).is_some();
            let pending_prompts = self.session_pending_prompts(&id, cx);
            let activity_at = item["lastActivityAt"].as_f64();
            let display_ms = activity_at
                .or_else(|| item["lastConnectedAt"].as_f64())
                .unwrap_or(0.);
            let when = ago(display_ms);
            let when_tip = activity_tooltip(display_ms, activity_at.is_some());
            if index > 0 {
                list = list.child(card_divider());
            }
            let trailing: AnyElement = if open {
                row()
                    .gap(px(5.))
                    .px(px(7.))
                    .py(px(2.))
                    .rounded_full()
                    .bg(rgb(0x15241a))
                    .child(status_dot(0x3fb950))
                    .child(text("Open", 11.5, 0x8fd9a8))
                    .into_any_element()
            } else {
                // A fixed column, so the times and servers line up down the list.
                div()
                    .id(("recent-when", index))
                    .w(px(56.))
                    .flex()
                    .justify_end()
                    .text_size(px(12.))
                    .text_color(rgb(FAINT))
                    .when_some(when_tip, |el, tip| {
                        el.tooltip(move |w, cx| Tooltip::text(tip.clone(), w, cx))
                            .tooltip_show_delay(std::time::Duration::from_millis(450))
                    })
                    .child(when.unwrap_or_default())
                    .into_any_element()
            };
            let choose = id.clone();
            list = list.child(
                pressable(
                    SharedString::from(format!("recent:{id}")),
                    cx,
                    move |s, _, _| s.choose(choose.clone()),
                )
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .px(px(14.))
                .py(px(10.))
                .hover(|s| s.bg(rgb(ROW_HOVER)))
                .focus_visible(|s| s.bg(rgb(0x1f1f1f)))
                .child(
                    div()
                        .flex_none()
                        .w(px(16.))
                        .flex()
                        .justify_center()
                        .children(mark.map(|m| m.icon(16.))),
                )
                .child(
                    row()
                        .flex_1()
                        .gap(px(7.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.5))
                                .text_color(rgb(STRONG))
                                .child(name.to_owned()),
                        )
                        .children(todo::pending_prompts_badge(
                            ("recent-todo", index),
                            pending_prompts,
                            false,
                            Some(todo::pending_prompts_tooltip(pending_prompts, false, false)),
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(FAINT))
                                .child(location),
                        ),
                )
                .child(div().flex_none().child(trailing))
                .child(
                    lucide_icon(LucideIcon::ChevronRight)
                        .size(px(14.))
                        .text_color(rgb(0x5a5a5a)),
                ),
            );
        }
        col().gap(px(10.)).child(header).child(list)
    }

    fn servers_view(&self, cx: &mut Context<Self>) -> Div {
        let header = row()
            .justify_between()
            .child(heading("Servers"))
            .child(header_link(
                "home-refresh",
                "Refresh",
                Some(LucideIcon::RefreshCw),
                cx,
                |s, _, _| s.call(json!({"op":"refresh"})),
            ));
        let mut list = list_card();
        for (index, acc) in items(&self.accounts["accounts"]).iter().enumerate() {
            let origin = strval(acc, "origin");
            let login = acc["loginOrigin"].as_str().unwrap_or(&origin);
            let gateway = acc["gateway"] == true;
            let account = strval(&acc["account"], "id");
            let name = strval(&acc["account"], "name");
            let error = strval(acc, "error");
            let days = acc["expiresAt"]
                .as_f64()
                .map(|at| ((at - now_ms()) / 86_400_000.).floor().max(0.) as u64);
            let signed_in = match (name.is_empty(), days) {
                (false, Some(0)) => format!("Signed in as {name} · sign-in expires today"),
                (false, Some(1)) => format!("Signed in as {name} · sign-in expires tomorrow"),
                (false, Some(d)) => format!("Signed in as {name} · sign-in expires in {d} days"),
                (false, None) => format!("Signed in as {name}"),
                (true, _) => "Signed in".into(),
            };
            let status = strval(acc, "status");
            let local_starting = self.is_starting_local_server()
                && is_local_server_origin(&origin)
                && !matches!(status.as_str(), "connected" | "expired" | "signing-out");
            let (dot, detail, detail_color) = if local_starting {
                (0xd29922, "Starting local Outpost server…".into(), MUTED)
            } else {
                match status.as_str() {
                    "connected" => (0x3fb950, signed_in, MUTED),
                    "checking" => (0xd29922, "Checking the connection…".into(), MUTED),
                    "expired" => (
                        0xf85149,
                        "Sign-in expired. Sign in again to use this server.".into(),
                        0xf0a0a0,
                    ),
                    "signing-out" => (FAINT, "Signing out…".into(), MUTED),
                    _ => (
                        0x6e6e6e,
                        if error.is_empty() {
                            "Can't reach this server right now.".into()
                        } else {
                            error
                        },
                        MUTED,
                    ),
                }
            };
            if index > 0 {
                list = list.child(card_divider());
            }
            let mut actions = row().flex_none().gap(px(6.));
            if status == "expired" {
                let again = login.to_owned();
                actions = actions.child(small_button(
                    SharedString::from(format!("{origin}:again")),
                    "Sign in again",
                    Some((LucideIcon::ExternalLink, true)),
                    cx,
                    move |s, _, _| s.call(json!({"op":"login","origin":again})),
                ));
            } else {
                let machines = origin.clone();
                actions = actions.child(small_button(
                    SharedString::from(format!("{origin}:machines")),
                    if acc["review"] == true {
                        "Review access"
                    } else if gateway && acc["serverName"].is_null() {
                        "Pair a server"
                    } else {
                        "Machines"
                    },
                    Some((LucideIcon::ExternalLink, true)),
                    cx,
                    move |_, _, cx| cx.open_url(&machines),
                ));
                if acc["canCreate"] == true {
                    let new = origin.clone();
                    actions = actions.child(small_button(
                        SharedString::from(format!("{origin}:new")),
                        "New session",
                        Some((LucideIcon::Plus, false)),
                        cx,
                        move |s, w, cx| s.create_form(new.clone(), account.clone(), w, cx),
                    ));
                }
            }
            let out = login.to_owned();
            // Sign out is the least used action on a server: quiet, not a button.
            actions = actions.child(
                small_button(
                    SharedString::from(format!("{origin}:signout")),
                    if gateway {
                        "Sign out of Gateway"
                    } else {
                        "Sign out"
                    },
                    None,
                    cx,
                    move |s, _, _| s.call(json!({"op":"logout","origin":out})),
                )
                .bg(rgba(0x00000000))
                .border_color(rgba(0x00000000))
                .text_color(rgb(MUTED)),
            );
            let status_indicator: AnyElement = if local_starting {
                lucide_icon(LucideIcon::LoaderCircle)
                    .size(px(13.))
                    .text_color(rgb(MUTED))
                    .spin()
                    .into_any_element()
            } else {
                status_dot(dot).into_any_element()
            };
            let server_health = &self.accounts["health"]["byOrigin"][&origin];
            let server_errors = server_health["errorCount"].as_u64().unwrap_or(0);
            let server_warnings = server_health["warningCount"].as_u64().unwrap_or(0);
            let server_issues = server_errors + server_warnings;
            list = list.child(
                row()
                    .flex_wrap()
                    .gap(px(12.))
                    .px(px(14.))
                    .py(px(12.))
                    .child(
                        row()
                            .flex_1()
                            .min_w(px(220.))
                            .gap(px(10.))
                            .child(status_indicator)
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        row()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(STRONG))
                                                    .child(
                                                        if let Some(name) = acc["serverName"].as_str() {
                                                            format!("{name} · {}", picker::display_server(login))
                                                        } else {
                                                            picker::display_server(login).to_owned()
                                                        },
                                                    ),
                                            )
                                            .when(server_issues > 0 && status == "connected", |r| {
                                                let pill_bg = if server_errors > 0 {
                                                    0x2c1616
                                                } else {
                                                    0x2b2210
                                                };
                                                let pill_fg = if server_errors > 0 {
                                                    0xf0a0a0
                                                } else {
                                                    0xe3b341
                                                };
                                                let noun = if server_issues == 1 {
                                                    "issue"
                                                } else {
                                                    "issues"
                                                };
                                                r.child(
                                                    row()
                                                        .flex_none()
                                                        .gap(px(4.))
                                                        .px(px(7.))
                                                        .py(px(1.))
                                                        .rounded_full()
                                                        .bg(rgb(pill_bg))
                                                        .child(
                                                            lucide_icon(LucideIcon::CircleExclamationPoint)
                                                                .size(px(11.))
                                                                .text_color(rgb(pill_fg)),
                                                        )
                                                        .child(text(
                                                            format!("{server_issues} {noun}"),
                                                            11.,
                                                            pill_fg,
                                                        )),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(rgb(detail_color))
                                            .child(detail),
                                    ),
                            ),
                    )
                    .child(actions),
            );
        }
        col().gap(px(10.)).child(header).child(list)
    }

    fn connect_view(&self, signed_in: bool, cx: &mut Context<Self>) -> Div {
        let mut card = list_card().p(px(16.)).gap(px(12.)).child(text(
            if signed_in {
                "Enter another server's address, such as your work's local server or your own hosted one. Its sessions open next to these. You approve the app in your browser, and the sign-in lasts 30 days."
            } else {
                "Enter your Outpost server's address. You can add more servers later and use all their sessions in one window. You approve the app in your browser, and the sign-in lasts 30 days."
            },
            12.5,
            MUTED,
        ));
        card = card.child(
            row()
                .gap(px(8.))
                .child(col().flex_1().child(field(&self.address)))
                .child(control_with_icon(
                    "Sign in with browser",
                    LucideIcon::ExternalLink,
                    true,
                    true,
                    cx,
                    |s, w, cx| s.submit(w, cx),
                )),
        );
        for sign in items(&self.accounts["signIns"]) {
            let origin = strval(sign, "origin");
            let phase = match strval(sign, "phase").as_str() {
                "opening" => "Opening your browser…",
                "waiting" => "Waiting for you to approve the app in your browser…",
                "saving" => "Finishing sign-in…",
                _ => "Signing in…",
            };
            let cancel = origin.clone();
            card = card.child(card_divider()).child(
                row()
                    .gap(px(10.))
                    .child(
                        lucide_icon(LucideIcon::LoaderCircle)
                            .size(px(14.))
                            .text_color(rgb(MUTED)),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(text(self.server_label(&origin).to_owned(), 13., STRONG))
                            .child(text(phase, 12., MUTED)),
                    )
                    .child(small_button(
                        SharedString::from(format!("{origin}:cancel")),
                        "Cancel",
                        None,
                        cx,
                        move |s, _, _| s.call(json!({"op":"cancel","origin":cancel})),
                    )),
            );
        }
        col()
            .gap(px(10.))
            .child(heading(if signed_in {
                "Add a server"
            } else {
                "Connect a server"
            }))
            .child(card)
    }
}

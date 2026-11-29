use super::*;

impl Workspace {
    pub(super) fn panel(&self, page: Page, cx: &mut Context<Self>) -> AnyElement {
        let mut content = col()
            .w_full()
            .max_w(px(680.))
            .mx_auto()
            .gap(px(11.))
            .py(px(55.));
        if !self.tabs.is_empty() {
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
                        .on_click(cx.listener(|s, _, w, cx| s.show(Page::Terminal, w, cx)))
                        .child(lucide_icon(LucideIcon::ArrowLeft).size(px(14.)))
                        .child("Back to terminal")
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
            Page::Compose => {}
            Page::Terminal => {}
        }
        div()
            .id("page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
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
        if signed_in || !items(&self.accounts["recent"]).is_empty() {
            view = view.child(self.recent_view(cx));
        }
        if signed_in {
            view = view.child(self.servers_view(cx));
        }
        view.child(self.connect_view(signed_in, cx))
    }

    fn recent_view(&self, cx: &mut Context<Self>) -> Div {
        let recent = items(&self.accounts["recent"]);
        let first_server = recent.first().map(|item| strval(item, "server"));
        // The server only tells sessions apart when they come from more than one.
        let several_servers = recent
            .iter()
            .any(|item| Some(strval(item, "server")) != first_server);
        let mut header = row().justify_between().child(heading("Recent sessions"));
        if !recent.is_empty() {
            header = header.child(header_link(
                "home-clear-recent",
                "Clear",
                None,
                cx,
                |s, _, _| s.call(json!({"op":"forget"})),
            ));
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
        for (index, item) in recent.iter().enumerate() {
            let id = strval(item, "id");
            let raw_title = strval(item, "title");
            let (name, machine) = picker::split_session_title(&raw_title);
            let server = strval(item, "server");
            let mark = AgentMark::get(item["tool"].as_str());
            let open = self.open_pane_for_session(item, cx).is_some();
            let when = ago(item["lastConnectedAt"].as_f64().unwrap_or(0.));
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
                    .w(px(56.))
                    .flex()
                    .justify_end()
                    .text_size(px(12.))
                    .text_color(rgb(FAINT))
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
                        .children(machine.map(|m| {
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(rgb(FAINT))
                                .child(m.to_owned())
                        })),
                )
                .when(several_servers, |r| {
                    r.child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(rgb(FAINT))
                            .child(picker::display_server(&server).to_owned()),
                    )
                })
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
            let (dot, detail, detail_color) = match status.as_str() {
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
            };
            if index > 0 {
                list = list.child(card_divider());
            }
            let mut actions = row().flex_none().gap(px(6.));
            if status == "expired" {
                let again = origin.clone();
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
                    "Machines",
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
            let out = origin.clone();
            // Sign out is the least used action on a server: quiet, not a button.
            actions = actions.child(
                small_button(
                    SharedString::from(format!("{origin}:signout")),
                    "Sign out",
                    None,
                    cx,
                    move |s, _, _| s.call(json!({"op":"logout","origin":out})),
                )
                .bg(rgba(0x00000000))
                .border_color(rgba(0x00000000))
                .text_color(rgb(MUTED)),
            );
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
                            .child(status_dot(dot))
                            .child(
                                col()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(STRONG))
                                            .child(picker::display_server(&origin).to_owned()),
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
                "Enter another server's address. You approve the app in your browser, and the sign-in lasts 30 days."
            } else {
                "Enter your Outpost server's address. You approve the app in your browser, and the sign-in lasts 30 days."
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
                            .child(text(
                                picker::display_server(&origin).to_owned(),
                                13.,
                                STRONG,
                            ))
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

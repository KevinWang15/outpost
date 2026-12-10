//! Manage proxies: the proxies of the session form's machine, on the form's server
//! account. They are stored on that machine; the session service reads and changes them through
//! the server, and words them with the web's code (`shared/proxies.ts`).
use super::session_form::{field_label, mono_field, subtle_action};
use super::*;

/// The machine whose proxies the page shows, and its Add or Edit proxy form.
pub(super) struct ProxyManager {
    pub(super) origin: String,
    pub(super) account_id: String,
    pub(super) target: String,
    pub(super) machine: String,
    /// The machine's proxies as the session service sends them, each with its one-line
    /// `summary`; Null until they arrive.
    pub(super) list: Value,
    /// New proxies' defaults, as the session service sends them: `noProxy` and `ports`.
    defaults: Value,
    pub(super) failed: bool,
    pub(super) editor: Option<ProxyEditor>,
    /// Saving or removing, until the session service answers.
    pub(super) busy: bool,
    /// The proxy being tested.
    pub(super) testing: Option<String>,
    /// The proxy added last here, which the session form chooses on the way back.
    pub(super) added: Option<String>,
    pub(super) name: Entity<InputState>,
    pub(super) host: Entity<InputState>,
    pub(super) port: Entity<InputState>,
    pub(super) username: Entity<InputState>,
    pub(super) password: Entity<InputState>,
    pub(super) no_proxy: Entity<InputState>,
}

/// Add proxy (no `id`) or Edit proxy.
pub(super) struct ProxyEditor {
    pub(super) id: Option<String>,
    title: String,
    has_password: bool,
    pub(super) kind: String,
    pub(super) tls: bool,
    pub(super) skip_tls: bool,
    pub(super) clear_password: bool,
}

impl ProxyManager {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        let input = |cx: &mut Context<Workspace>, placeholder: &'static str, max: usize| {
            cx.new(|cx| InputState::new(cx).placeholder(placeholder).max_length(max))
        };
        Self {
            origin: String::new(),
            account_id: String::new(),
            target: String::new(),
            machine: String::new(),
            list: Value::Null,
            defaults: Value::Null,
            failed: false,
            editor: None,
            busy: false,
            testing: None,
            added: None,
            name: input(cx, "Office proxy", 80),
            host: input(cx, "proxy.example.com", 253),
            port: input(cx, "3128", 5),
            username: input(cx, "", 255),
            password: cx.new(|cx| InputState::new(cx).masked(true).max_length(255)),
            no_proxy: input(cx, "localhost, .internal.example.com, 10.0.0.0/8", 4096),
        }
    }

    /// Whether a service event is about the machine this page shows.
    fn shows(&self, e: &Value) -> bool {
        e["origin"] == self.origin.as_str()
            && e["accountId"] == self.account_id.as_str()
            && e["target"] == self.target.as_str()
    }

    fn scope(&self, op: &str) -> Value {
        json!({ "op": op, "origin": self.origin, "accountId": self.account_id, "target": self.target })
    }

    fn default_port(&self, kind: &str) -> String {
        self.defaults["ports"][kind]
            .as_u64()
            .map(|port| port.to_string())
            .unwrap_or_default()
    }

    fn set(input: &Entity<InputState>, value: String, cx: &mut App) {
        input.update(cx, |i, cx| i.set_value_silent(value, cx));
    }

    /// The form as typed (`ProxyForm` in shared/proxies.ts).
    fn form(&self, editor: &ProxyEditor, cx: &App) -> Value {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_owned();
        json!({
            "name": value(&self.name),
            "type": editor.kind,
            "host": value(&self.host),
            "port": value(&self.port),
            "username": value(&self.username),
            "password": value(&self.password),
            "clearPassword": editor.clear_password,
            "tls": editor.tls,
            "skipTlsVerify": editor.skip_tls,
            "noProxy": value(&self.no_proxy),
        })
    }
}

impl Workspace {
    /// Manage proxies, from the session form's Proxy field: its machine's proxies.
    pub(super) fn open_proxies(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.form.target.is_empty() {
            return;
        }
        let machine = self.form.machine_name();
        let manager = &mut self.proxies;
        manager.origin = self.form.origin.clone();
        manager.account_id = self.form.account_id.clone();
        manager.target = self.form.target.clone();
        manager.machine = machine;
        manager.list = Value::Null;
        manager.failed = false;
        manager.editor = None;
        manager.busy = false;
        manager.testing = None;
        manager.added = None;
        self.form.reveal.page().set_offset(point(px(0.), px(0.)));
        self.show(Page::Proxies, w, cx);
        self.call(self.proxies.scope("proxies"));
    }

    /// Back to the session form, which then lists the proxies as they are now and
    /// chooses one added here.
    pub(super) fn close_proxies(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(added) = self.proxies.added.take()
            && items(&self.form.options["proxies"]).iter().any(|p| p["id"] == added.as_str())
        {
            self.form.proxy = added;
        }
        self.proxies.editor = None;
        self.show(Page::SessionForm, w, cx);
        self.sync_tool_select(cx);
    }

    pub(super) fn handle_proxies(&mut self, e: &Value, cx: &mut Context<Self>) {
        if !self.proxies.shows(e) {
            return;
        }
        self.proxies.list = e["proxies"].clone();
        self.proxies.defaults = e["defaults"].clone();
        self.proxies.failed = false;
        self.proxies.busy = false;
        // The session form offers them too, at once.
        if self.form.origin == e["origin"]
            && self.form.account_id == e["accountId"]
            && self.form.target == e["target"]
            && self.form.options.is_object()
        {
            let choices: Vec<Value> = items(&e["proxies"])
                .iter()
                .map(|p| json!({ "id": p["id"], "name": p["name"] }))
                .collect();
            self.form.options["proxies"] = Value::Array(choices);
            self.sync_tool_select(cx);
        }
        cx.notify();
    }

    pub(super) fn handle_proxy_saved(&mut self, e: &Value, cx: &mut Context<Self>) {
        if !self.proxies.shows(e) {
            return;
        }
        self.proxies.editor = None;
        if e["added"] == true {
            self.proxies.added = Some(strval(e, "id"));
        }
        cx.notify();
    }

    pub(super) fn handle_proxy_tested(&mut self, e: &Value, cx: &mut Context<Self>) {
        if !self.proxies.shows(e) {
            return;
        }
        self.proxies.testing = None;
        self.show_toast(None, strval(e, "message"), false, cx);
    }

    /// A proxy operation failed; its error window says why.
    pub(super) fn proxy_failed(&mut self, op: &str) {
        self.proxies.busy = false;
        self.proxies.testing = None;
        if op == "proxies" {
            self.proxies.failed = true;
        }
    }

    pub(super) fn add_proxy(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let manager = &mut self.proxies;
        let port = manager.default_port("http");
        let no_proxy = items(&manager.defaults["noProxy"])
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        for (input, value) in [
            (&manager.name, String::new()),
            (&manager.host, String::new()),
            (&manager.port, port),
            (&manager.username, String::new()),
            (&manager.password, String::new()),
            (&manager.no_proxy, no_proxy),
        ] {
            ProxyManager::set(input, value, cx);
        }
        manager.password.update(cx, |p, cx| {
            p.set_placeholder("", cx);
            p.set_disabled(false, cx);
        });
        manager.editor = Some(ProxyEditor {
            id: None,
            title: "Add a proxy".into(),
            has_password: false,
            kind: "http".into(),
            tls: false,
            skip_tls: false,
            clear_password: false,
        });
        manager.name.read(cx).focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    pub(super) fn edit_proxy(&mut self, proxy: &Value, w: &mut Window, cx: &mut Context<Self>) {
        let manager = &mut self.proxies;
        let no_proxy = items(&proxy["noProxy"])
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        for (input, value) in [
            (&manager.name, strval(proxy, "name")),
            (&manager.host, strval(proxy, "host")),
            (&manager.port, proxy["port"].as_u64().map(|p| p.to_string()).unwrap_or_default()),
            (&manager.username, strval(proxy, "username")),
            (&manager.password, String::new()),
            (&manager.no_proxy, no_proxy),
        ] {
            ProxyManager::set(input, value, cx);
        }
        let has_password = proxy["hasPassword"] == true;
        manager.password.update(cx, |p, cx| {
            p.set_placeholder(if has_password { "Unchanged" } else { "" }, cx);
            p.set_disabled(false, cx);
        });
        manager.editor = Some(ProxyEditor {
            id: Some(strval(proxy, "id")),
            title: format!("Edit {}", strval(proxy, "name")),
            has_password,
            kind: strval(proxy, "type"),
            tls: proxy["tls"] == true,
            skip_tls: proxy["skipTlsVerify"] == true,
            clear_password: false,
        });
        manager.name.read(cx).focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    /// Choose HTTP or SOCKS5. A port left at the other type's usual one follows it.
    pub(super) fn set_proxy_kind(&mut self, kind: &str, cx: &mut Context<Self>) {
        let manager = &mut self.proxies;
        let Some(before) = manager.editor.as_ref().map(|e| e.kind.clone()) else {
            return;
        };
        if before == kind {
            return;
        }
        if manager.port.read(cx).value() == manager.default_port(&before) {
            let port = manager.default_port(kind);
            ProxyManager::set(&manager.port, port, cx);
        }
        if let Some(editor) = manager.editor.as_mut() {
            editor.kind = kind.to_owned();
        }
        cx.notify();
    }

    pub(super) fn save_proxy(&mut self, cx: &mut Context<Self>) {
        let manager = &self.proxies;
        let Some(editor) = manager.editor.as_ref().filter(|_| !manager.busy) else {
            return;
        };
        let mut save = manager.scope("saveProxy");
        save["form"] = manager.form(editor, cx);
        if let Some(id) = &editor.id {
            save["id"] = json!(id);
        }
        self.proxies.busy = true;
        self.call(save);
        cx.notify();
    }

    pub(super) fn remove_proxy(&mut self, id: String, name: String, w: &mut Window, cx: &mut Context<Self>) {
        confirm(
            &format!("Remove {name}?"),
            "Sessions can no longer choose it. A proxy that a session uses cannot be removed.",
            ["Cancel", "Remove proxy"],
            w,
            cx,
            move |s, _, cx| {
                let mut remove = s.proxies.scope("removeProxy");
                remove["id"] = json!(id);
                s.proxies.busy = true;
                s.call(remove);
                cx.notify();
            },
        );
    }

    pub(super) fn test_proxy(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        let mut test = self.proxies.scope("testProxy");
        test["id"] = json!(id);
        test["name"] = json!(name);
        self.proxies.testing = Some(id);
        self.call(test);
        cx.notify();
    }

    pub(super) fn proxies_view(&self, cx: &Context<Self>) -> Div {
        let manager = &self.proxies;
        let machine = if manager.machine.is_empty() {
            "This machine".to_owned()
        } else {
            manager.machine.clone()
        };
        let header = col()
            .gap(px(4.))
            .child(text("PROXIES", 10., 0x808080).font_weight(FontWeight::SEMIBOLD))
            .child(text(machine.clone(), 26., 0xfafafa).font_weight(FontWeight::SEMIBOLD))
            .child(text(
                "Stored on this machine. A session set to a proxy reaches the network through it; its connection to Outpost is unchanged.",
                12.5,
                0x888888,
            ));
        let page = col().w_full().gap(px(16.)).child(header);
        if let Some(editor) = &manager.editor {
            return page.child(self.proxy_editor_view(editor, cx));
        }

        let mut list = card().child(self.proxy_server_row()).child(card_divider());
        let proxies = items(&manager.list);
        if manager.list.is_null() {
            let mut status_row = row().gap(px(8.)).px(px(16.)).py(px(14.));
            if !manager.failed {
                status_row = status_row.child(
                    lucide_icon(LucideIcon::LoaderCircle)
                        .size(px(13.))
                        .text_color(rgb(0x9a9a9a))
                        .spin(),
                );
            }
            list = list.child(status_row.child(text(
                if manager.failed {
                    "Could not load the proxies."
                } else {
                    "Loading proxies…"
                },
                12.5,
                0x9a9a9a,
            )));
        } else if proxies.is_empty() {
            list = list.child(
                col().px(px(16.)).py(px(14.)).child(text(
                    format!("No proxies on {machine} yet. Sessions connect directly."),
                    12.5,
                    0x9a9a9a,
                )),
            );
        }
        for (index, proxy) in proxies.iter().enumerate() {
            if index > 0 {
                list = list.child(card_divider());
            }
            let id = strval(proxy, "id");
            let name = strval(proxy, "name");
            let testing = manager.testing.as_deref() == Some(id.as_str());
            let (test_id, test_name) = (id.clone(), name.clone());
            let (remove_id, remove_name) = (id.clone(), name.clone());
            let edited = proxy.clone();
            list = list.child(
                row()
                    .gap(px(10.))
                    .px(px(16.))
                    .py(px(10.))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(text(name.clone(), 13., 0xe8e8e8).font_weight(FontWeight::MEDIUM))
                            .child(text(strval(proxy, "summary"), 11.5, 0x8a8a8a)),
                    )
                    .child(
                        Button::new(SharedString::from(format!("test-proxy-{id}")))
                            .secondary()
                            .leading_icon(LucideIcon::Plug)
                            .label("Test")
                            .loading(testing)
                            .tooltip_text("Fetch a test page through the proxy, as a session’s coding tool would")
                            .disabled(manager.testing.is_some() || manager.busy)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.test_proxy(test_id.clone(), test_name.clone(), cx)
                            })),
                    )
                    .child(
                        Button::icon(SharedString::from(format!("edit-proxy-{id}")), LucideIcon::Pencil)
                            .ghost()
                            .tooltip_text(format!("Edit {name}"))
                            .disabled(manager.busy)
                            .on_click(cx.listener(move |s, _, w, cx| s.edit_proxy(&edited, w, cx))),
                    )
                    .child(
                        Button::icon(SharedString::from(format!("remove-proxy-{id}")), LucideIcon::Trash)
                            .ghost()
                            .tooltip_text(format!("Remove {name}"))
                            .disabled(manager.busy)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.remove_proxy(remove_id.clone(), remove_name.clone(), w, cx)
                            })),
                    ),
            );
        }
        let mut actions = row().gap(px(12.)).child(
            Button::new("add-proxy")
                .primary()
                .leading_icon(LucideIcon::Plus)
                .label("Add proxy")
                .disabled(manager.list.is_null() || manager.busy)
                .on_click(cx.listener(|s, _, w, cx| s.add_proxy(w, cx))),
        );
        if manager.failed {
            actions = actions.child(subtle_action(
                "retry-proxies",
                LucideIcon::RefreshCw,
                "Try again",
                false,
                cx,
                |s, _, cx| {
                    s.proxies.failed = false;
                    s.call(s.proxies.scope("proxies"));
                    cx.notify();
                },
            ));
        }
        page.child(list).child(actions)
    }

    /// Which server account the machine is on: Outpost Desktop can be signed in to several.
    fn proxy_server_row(&self) -> Div {
        row()
            .px(px(16.))
            .py(px(10.))
            .gap(px(8.))
            .child(
                lucide_icon(LucideIcon::Globe)
                    .size(px(13.))
                    .text_color(rgb(0x7c7c7c)),
            )
            .child(text(
                picker::display_server(&self.proxies.origin).to_owned(),
                12.,
                0x9a9a9a,
            ))
    }

    fn proxy_editor_view(&self, editor: &ProxyEditor, cx: &Context<Self>) -> Div {
        let manager = &self.proxies;
        let hint = |s: &'static str| text(s, 11.5, 0x7e7e7e);
        let kind = |id: &'static str, value: &'static str, label: &'static str| {
            Button::new(id)
                .secondary()
                .label(label)
                .selected(editor.kind == value)
                .on_click(cx.listener(move |s, _, _, cx| s.set_proxy_kind(value, cx)))
        };
        let section = || col().gap(px(7.)).p(px(16.));
        let mut form = card()
            .child(self.proxy_server_row())
            .child(card_divider())
            .child(
                section()
                    .child(text(editor.title.clone(), 15., 0xf2f2f2).font_weight(FontWeight::SEMIBOLD)),
            )
            .child(card_divider())
            .child(section().child(field_label("Name")).child(field(&manager.name)))
            .child(card_divider())
            .child(
                section().child(field_label("Type")).child(
                    row().child(
                        button_group()
                            .child(kind("proxy-type-http", "http", "HTTP (CONNECT)"))
                            .child(kind("proxy-type-socks5", "socks5", "SOCKS5")),
                    ),
                ),
            )
            .child(card_divider())
            .child(
                row()
                    .gap(px(12.))
                    .p(px(16.))
                    .child(
                        col()
                            .flex_1()
                            .gap(px(7.))
                            .child(field_label("Host"))
                            .child(mono_field(&manager.host)),
                    )
                    .child(
                        col()
                            .w(px(120.))
                            .gap(px(7.))
                            .child(field_label("Port"))
                            .child(mono_field(&manager.port)),
                    ),
            )
            .child(card_divider())
            .child(
                row()
                    .gap(px(12.))
                    .p(px(16.))
                    .child(
                        col()
                            .flex_1()
                            .gap(px(7.))
                            .child(field_label("Username (optional)"))
                            .child(field(&manager.username)),
                    )
                    .child(
                        col()
                            .flex_1()
                            .gap(px(7.))
                            .child(field_label("Password"))
                            .child(field(&manager.password)),
                    ),
            );
        let mut options = col().gap(px(10.)).p(px(16.));
        if editor.has_password {
            options = options.child(
                checkbox("proxy-clear-password", editor.clear_password)
                    .label("Remove the stored password")
                    .on_change(cx.listener(|s, checked: &bool, _, cx| {
                        if let Some(editor) = s.proxies.editor.as_mut() {
                            editor.clear_password = *checked;
                        }
                        let clear = *checked;
                        s.proxies.password.update(cx, |p, cx| p.set_disabled(clear, cx));
                        cx.notify();
                    })),
            );
        }
        if editor.kind == "http" {
            options = options.child(
                checkbox("proxy-tls", editor.tls)
                    .label("Reach the proxy over TLS (an https:// proxy)")
                    .on_change(cx.listener(|s, checked: &bool, _, cx| {
                        if let Some(editor) = s.proxies.editor.as_mut() {
                            editor.tls = *checked;
                        }
                        cx.notify();
                    })),
            );
            if editor.tls {
                options = options.child(
                    checkbox("proxy-skip-tls", editor.skip_tls)
                        .label("Skip verifying the proxy’s certificate")
                        .on_change(cx.listener(|s, checked: &bool, _, cx| {
                            if let Some(editor) = s.proxies.editor.as_mut() {
                                editor.skip_tls = *checked;
                            }
                            cx.notify();
                        })),
                );
            }
        }
        if editor.has_password || editor.kind == "http" {
            form = form.child(card_divider()).child(options);
        }
        form = form.child(card_divider()).child(
            section()
                .child(field_label("No proxy for"))
                .child(mono_field(&manager.no_proxy))
                .child(hint(
                    "Hosts, domains and IPv4 ranges the session reaches directly, separated by commas.",
                )),
        );
        let adding = editor.id.is_none();
        let footer = row()
            .gap(px(12.))
            .child(
                Button::new("save-proxy")
                    .primary()
                    .label(match (adding, manager.busy) {
                        (_, true) => "Saving…",
                        (true, false) => "Add proxy",
                        (false, false) => "Save",
                    })
                    .disabled(manager.busy)
                    .on_click(cx.listener(|s, _, _, cx| s.save_proxy(cx))),
            )
            .child(
                Button::new("cancel-proxy")
                    .secondary()
                    .label("Cancel")
                    .disabled(manager.busy)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.proxies.editor = None;
                        cx.notify();
                    })),
            );
        col().gap(px(16.)).child(form).child(footer)
    }
}

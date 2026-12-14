//! Connection settings belong to a remote machine. Keep secret inputs out
//! of the catalogue, the login store, draft history and rendered summaries.
use super::{controls::*, *};
use gpui::components::input;
use outpost_client::{
    catalogue::Target,
    profiles::{ListedProvider, ListedProxy, ProfileHost, ProviderView, ProxyDefaults, ProxyView},
};
use outpost_protocol::{provider::ProviderApi, proxy::ProxyType};
use serde_json::{Value, json};

pub(super) struct Manager {
    target: Target,
    list: Option<Profiles>,
    editor: Option<Editor>,
    remove: bool,
}
struct Profiles {
    providers: Vec<ListedProvider>,
    proxies: Vec<ListedProxy>,
    defaults: ProxyDefaults,
}
struct Editor {
    id: Option<String>,
    name: Entity<InputState>,
    secret: Entity<InputState>,
    skip_verify: bool,
    details: Details,
}
enum Details {
    Provider {
        api: ProviderApi,
        url: Entity<InputState>,
        model: Entity<InputState>,
    },
    Proxy {
        kind: ProxyType,
        host: Entity<InputState>,
        port: Entity<InputState>,
        username: Entity<InputState>,
        bypass: Entity<InputState>,
        tls: bool,
        clear: bool,
    },
}
fn secret(saved: bool, cx: &mut Context<Phone>) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(cx)
            .size(ComponentSize::Xl)
            .masked(true)
            .placeholder(if saved {
                "Leave blank to keep saved value"
            } else {
                "Enter secret"
            })
    })
}

impl Editor {
    fn provider(p: Option<&ProviderView>, cx: &mut Context<Phone>) -> Self {
        Self {
            id: p.map(|v| v.id.clone()),
            name: field("Provider name", p.map_or("", |v| &v.name), 80, cx),
            secret: secret(p.is_some_and(|v| v.has_api_key), cx),
            skip_verify: p.is_some_and(|v| v.skip_tls_verify),
            details: Details::Provider {
                api: p
                    .and_then(|v| ProviderApi::ALL.into_iter().find(|a| a.as_str() == v.api))
                    .unwrap_or(ProviderApi::OpenAiResponses),
                url: field("https://…", p.map_or("", |v| &v.base_url), 2048, cx),
                model: field(
                    "Optional",
                    p.and_then(|v| v.model.as_deref()).unwrap_or_default(),
                    200,
                    cx,
                ),
            },
        }
    }
    fn proxy(p: Option<&ProxyView>, defaults: &ProxyDefaults, cx: &mut Context<Phone>) -> Self {
        let socks = p.is_some_and(|v| v.kind == "socks5");
        let kind = if socks {
            ProxyType::Socks5
        } else {
            ProxyType::Http
        };
        let port = p
            .map(|v| v.port.to_string())
            .unwrap_or_else(|| defaults.ports["http"].to_string());
        Self {
            id: p.map(|v| v.id.clone()),
            name: field("Proxy name", p.map_or("", |v| &v.name), 80, cx),
            secret: secret(p.is_some_and(|v| v.has_password), cx),
            skip_verify: p.is_some_and(|v| v.skip_tls_verify),
            details: Details::Proxy {
                kind,
                port: field("Port", &port, 5, cx),
                host: field("Proxy host", p.map_or("", |v| &v.host), 253, cx),
                username: field(
                    "Optional",
                    p.and_then(|v| v.username.as_deref()).unwrap_or_default(),
                    255,
                    cx,
                ),
                bypass: field(
                    "Comma-separated hosts",
                    &p.map_or(&defaults.no_proxy, |v| &v.no_proxy).join(", "),
                    16400,
                    cx,
                ),
                tls: p.is_some_and(|v| v.tls),
                clear: false,
            },
        }
    }
    fn form(&self, cx: &App) -> Value {
        let name = self.name.read(cx).value();
        let secret = self.secret.read(cx).value();
        match &self.details {
            Details::Provider { api, url, model } => {
                json!({
                    "name": name,
                    "api": api,
                    "baseUrl": url.read(cx).value(),
                    "model": model.read(cx).value(),
                    "apiKey": secret,
                    "skipTlsVerify": self.skip_verify
                })
            }
            Details::Proxy {
                kind,
                host,
                port,
                username,
                bypass,
                tls,
                clear,
            } => {
                json!({
                    "name": name,
                    "type": kind,
                    "host": host.read(cx).value(),
                    "port": port.read(cx).value(),
                    "username": username.read(cx).value(),
                    "noProxy": bypass.read(cx).value(),
                    "password": secret,
                    "clearPassword": clear,
                    "tls": tls,
                    "skipTlsVerify": *tls && self.skip_verify
                })
            }
        }
    }
}
#[derive(Clone, Copy)]
enum Op {
    Save,
    Remove,
    Test,
}
fn option(id: impl Into<ElementId>, name: &'static str, selected: bool) -> Stateful<Div> {
    row(
        id,
        if selected {
            LucideIcon::CircleCheck
        } else {
            LucideIcon::Circle
        },
        name,
    )
    .aria_selected(selected)
}
impl Phone {
    pub(super) fn manage_profiles(&mut self, cx: &mut Context<Self>) {
        if let Some(target) = self.catalogue.targets.first().cloned() {
            self.load_profiles(target, cx);
        }
    }
    fn load_profiles(&mut self, target: Target, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        self.profiles = Some(Manager {
            target: target.clone(),
            list: None,
            editor: None,
            remove: false,
        });
        self.page = Page::Profiles;
        self.run(
            async move {
                let host = account.profiles();
                let (providers, (proxies, defaults)) =
                    tokio::try_join!(host.providers(&target.id), host.proxies(&target.id))?;
                Ok(Profiles {
                    providers,
                    proxies,
                    defaults,
                })
            },
            |s, list, _| {
                if let Some(m) = &mut s.profiles {
                    m.list = Some(list)
                }
            },
            cx,
        );
    }
    pub(super) fn close_profiles(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() && self.profiles.as_ref().is_some_and(|m| m.editor.is_some()) {
            return;
        }
        self.dismiss_keyboard(w, cx);
        self.notice = None;
        self.job = None;
        if let Some(m) = &mut self.profiles {
            if m.remove {
                m.remove = false;
                cx.notify();
                return;
            }
            if m.editor.take().is_some() {
                cx.notify();
                return;
            }
        }
        self.profiles = None;
        self.page = Page::Accounts;
        cx.notify();
    }
    fn profile_operation(&mut self, op: Op, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        let (Some(account), Some(manager)) = (self.account.clone(), &self.profiles) else {
            return;
        };
        let Some(e) = &manager.editor else { return };
        if self.job.is_some() {
            return;
        }
        let id = e.id.clone();
        let target = manager.target.clone();
        let machine = target.id.clone();
        let provider = matches!(e.details, Details::Provider { .. });
        let form = matches!(op, Op::Save).then(|| e.form(cx));
        self.run(
            async move {
                let host = account.profiles();
                match (op, provider, id.as_deref()) {
                    (Op::Test, false, Some(id)) => {
                        return host.test_proxy(&machine, id).await.map(Some);
                    }
                    (Op::Remove, true, Some(id)) => host.remove_provider(&machine, id).await?,
                    (Op::Remove, false, Some(id)) => host.remove_proxy(&machine, id).await?,
                    (Op::Save, true, id) => {
                        host.save_provider(&machine, form.unwrap(), id).await?;
                    }
                    (Op::Save, false, id) => {
                        host.save_proxy(&machine, form.unwrap(), id).await?;
                    }
                    _ => return Err(outpost_client::ServiceError::new("Select a saved profile.")),
                }
                Ok(None)
            },
            move |s, message, cx| {
                if let Some(message) = message {
                    s.notice = Some(message)
                } else {
                    s.load_profiles(target, cx)
                }
            },
            cx,
        );
    }
    fn profile_editor(&self, m: &Manager, e: &Editor, cx: &mut Context<Self>) -> Div {
        let provider = matches!(e.details, Details::Provider { .. });
        let title = match (provider, e.id.is_some()) {
            (true, true) => "Edit provider",
            (true, false) => "New provider",
            (false, true) => "Edit proxy",
            _ => "New proxy",
        };
        let panel = self.panel(title, Self::close_profiles, cx);
        if self.job.is_some() {
            return panel.child(div().px(px(18.)).child(section("Working…")));
        }
        if m.remove {
            return panel.child(scroll(
                "remove-profile",
                div()
                    .child(section(format!("Remove {}?", e.name.read(cx).value())))
                    .child(hint(
                        "This removes the configuration from the remote machine.",
                    ))
                    .child(
                        action("remove-profile-confirm", "Remove", true)
                            .mt(px(16.))
                            .on_click(
                                cx.listener(|s, _, w, cx| s.profile_operation(Op::Remove, w, cx)),
                            ),
                    ),
            ));
        }
        let mut body = div()
            .child(hint(m.target.name.clone()))
            .child(section("Name"))
            .child(input(&e.name).w_full());
        let mut kinds = group();
        match &e.details {
            Details::Provider { api, url, model } => {
                for a in ProviderApi::ALL {
                    kinds = kinds.child(option(a.as_str(), a.label(), *api == a).on_click(
                        cx.listener(move |s, _, _, cx| {
                            if let Some(e) = s.profiles.as_mut().and_then(|m| m.editor.as_mut())
                                && let Details::Provider { api, .. } = &mut e.details
                            {
                                *api = a;
                                cx.notify();
                            }
                        }),
                    ));
                }
                body = body
                    .child(section("API"))
                    .child(kinds)
                    .child(section("Base URL"))
                    .child(input(url).w_full())
                    .child(section("API key"))
                    .child(input(&e.secret).w_full())
                    .child(section("Model"))
                    .child(input(model).w_full());
            }
            Details::Proxy {
                kind,
                host,
                port,
                username,
                bypass,
                tls,
                clear,
            } => {
                for k in [ProxyType::Http, ProxyType::Socks5] {
                    kinds = kinds.child(option(k.label(), k.label(), *kind == k).on_click(
                        cx.listener(move |s, _, _, cx| {
                            if let Some(e) = s.profiles.as_mut().and_then(|m| m.editor.as_mut())
                                && let Details::Proxy {
                                    kind, port, tls, ..
                                } = &mut e.details
                            {
                                if port.read(cx).value() == kind.default_port().to_string() {
                                    port.update(cx, |p, cx| {
                                        p.set_value_silent(k.default_port().to_string(), cx)
                                    });
                                }
                                *kind = k;
                                if k == ProxyType::Socks5 {
                                    *tls = false;
                                }
                                cx.notify();
                            }
                        }),
                    ));
                }
                body = body
                    .child(section("Type"))
                    .child(kinds)
                    .child(section("Host"))
                    .child(input(host).w_full())
                    .child(section("Port"))
                    .child(input(port).w_full())
                    .when(*kind == ProxyType::Http, |d| {
                        d.child(
                            group().mt(px(10.)).child(
                                toggle_row("use-tls", LucideIcon::LockKeyhole, "Use TLS", *tls)
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if let Some(e) =
                                            s.profiles.as_mut().and_then(|m| m.editor.as_mut())
                                            && let Details::Proxy { tls, .. } = &mut e.details
                                        {
                                            *tls = !*tls;
                                            cx.notify()
                                        }
                                    })),
                            ),
                        )
                    })
                    .child(section("Username"))
                    .child(input(username).w_full())
                    .when(!clear, |d| {
                        d.child(section("Password"))
                            .child(input(&e.secret).w_full())
                    })
                    .when(e.id.is_some(), |d| {
                        d.child(
                            group().mt(px(10.)).child(
                                toggle_row(
                                    "clear-password",
                                    LucideIcon::Trash,
                                    "Remove saved password",
                                    *clear,
                                )
                                .on_click(cx.listener(
                                    |s, _, _, cx| {
                                        if let Some(e) =
                                            s.profiles.as_mut().and_then(|m| m.editor.as_mut())
                                            && let Details::Proxy { clear, .. } = &mut e.details
                                        {
                                            *clear = !*clear;
                                            cx.notify()
                                        }
                                    },
                                )),
                            ),
                        )
                    })
                    .child(section("Bypass proxy for"))
                    .child(input(bypass).w_full());
            }
        }
        if provider || matches!(e.details, Details::Proxy { tls: true, .. }) {
            body = body.child(
                group().mt(px(12.)).child(
                    toggle_row(
                        "verify-tls",
                        LucideIcon::ShieldCheck,
                        "Verify TLS certificate",
                        !e.skip_verify,
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(e) = s.profiles.as_mut().and_then(|m| m.editor.as_mut()) {
                            e.skip_verify = !e.skip_verify;
                            cx.notify();
                        }
                    })),
                ),
            );
        }
        if e.id.is_some() {
            body = body.child(
                group()
                    .mt(px(16.))
                    .when(!provider, |d| {
                        d.child(
                            row("test-proxy", LucideIcon::Network, "Test saved proxy").on_click(
                                cx.listener(|s, _, w, cx| s.profile_operation(Op::Test, w, cx)),
                            ),
                        )
                    })
                    .child(row("remove-profile", LucideIcon::Trash, "Remove").on_click(
                        cx.listener(|s, _, w, cx| {
                            s.dismiss_keyboard(w, cx);
                            if let Some(m) = &mut s.profiles {
                                m.remove = true;
                                cx.notify();
                            }
                        }),
                    )),
            );
        }
        panel.child(scroll("profile-editor", body)).child(
            action("save-profile", "Save", true)
                .mx(px(18.))
                .my(px(12.))
                .on_click(cx.listener(|s, _, w, cx| s.profile_operation(Op::Save, w, cx))),
        )
    }
    pub(super) fn profiles_view(&self, cx: &mut Context<Self>) -> Div {
        let m = self.profiles.as_ref().expect("machine settings");
        if let Some(e) = &m.editor {
            return self.profile_editor(m, e, cx);
        }
        let mut machines = group();
        for (i, t) in self.catalogue.targets.iter().enumerate() {
            let target = t.clone();
            machines = machines.child(
                row(("target", i), LucideIcon::Server, t.name.clone())
                    .when(t == &m.target, |d| {
                        d.child(
                            lucide_icon(LucideIcon::Check)
                                .size(px(18.))
                                .color(rgb(TEXT)),
                        )
                    })
                    .on_click(cx.listener(move |s, _, _, cx| s.load_profiles(target.clone(), cx))),
            );
        }
        let mut body = div().child(section("Machine")).child(machines);
        if let Some(list) = &m.list {
            let mut providers = group();
            for (i, p) in list.providers.iter().enumerate() {
                let v = p.view.clone();
                providers = providers.child(
                    row(("provider", i), LucideIcon::Server, v.name.clone())
                        .child(chevron())
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(m) = &mut s.profiles {
                                m.editor = Some(Editor::provider(Some(&v), cx));
                                cx.notify();
                            }
                        })),
                );
            }
            body = body
                .child(section("Model providers"))
                .child(providers.child(
                    row("add-provider", LucideIcon::Plus, "Add provider").on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(m) = &mut s.profiles {
                                m.editor = Some(Editor::provider(None, cx));
                                cx.notify();
                            }
                        },
                    )),
                ));
            let mut proxies = group();
            for (i, p) in list.proxies.iter().enumerate() {
                let v = p.view.clone();
                proxies = proxies.child(
                    row(("proxy", i), LucideIcon::Network, v.name.clone())
                        .child(chevron())
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(m) = &mut s.profiles
                                && let Some(list) = &m.list
                            {
                                m.editor = Some(Editor::proxy(Some(&v), &list.defaults, cx));
                                cx.notify();
                            }
                        })),
                );
            }
            body = body.child(section("Network proxies")).child(proxies.child(
                row("add-proxy", LucideIcon::Plus, "Add proxy").on_click(cx.listener(
                    |s, _, _, cx| {
                        if let Some(m) = &mut s.profiles
                            && let Some(list) = &m.list
                        {
                            m.editor = Some(Editor::proxy(None, &list.defaults, cx));
                            cx.notify();
                        }
                    },
                )),
            ));
        } else if self.job.is_some() {
            body = body.child(hint("Loading…"))
        }
        self.panel("Providers and proxies", Self::close_profiles, cx)
            .child(scroll("machine-profiles", body))
    }
}

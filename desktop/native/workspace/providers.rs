//! Manage providers: the 3rd-party model providers of the session form's machine,
//! on the form's server account. Stored owner-only on that machine; tokens never leave it.
use super::session_form::{field_label, mono_field, subtle_action};
use super::*;

pub(super) const PROVIDER_APIS: &[(&str, &str)] = &[
    ("anthropic", "Anthropic"),
    ("openai-responses", "OpenAI Responses"),
    ("openai-completions", "OpenAI Chat"),
    ("gemini", "Gemini"),
];

pub(super) fn provider_api_label(api: &str) -> &str {
    PROVIDER_APIS
        .iter()
        .find_map(|&(key, label)| (key == api).then_some(label))
        .unwrap_or(api)
}

pub(super) fn harness_provider_apis(tool: &str) -> &'static [&'static str] {
    match tool {
        "claude" => &["anthropic"],
        "codex" => &["openai-responses"],
        "kimi" => &["openai-completions", "anthropic"],
        "deepseek" => &["anthropic", "openai-responses", "openai-completions"],
        "antigravity" => &["openai-completions", "gemini"],
        "pi" | "omp" | "opencode" => &["anthropic", "openai-responses", "openai-completions", "gemini"],
        "nex" => &["openai-responses"],
        _ => &["anthropic", "openai-responses", "openai-completions", "gemini"],
    }
}

pub(super) fn provider_supports_tool(api: &str, tool: &str) -> bool {
    harness_provider_apis(tool).contains(&api)
}

fn format_api_list(apis: &[&str]) -> String {
    let labels: Vec<&str> = apis.iter().map(|a| provider_api_label(a)).collect();
    match labels.as_slice() {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [a, b] => format!("{a} or {b}"),
        [head @ .., last] => format!("{}, or {last}", head.join(", ")),
    }
}

pub(super) fn tool_provider_hint(tool: &str, tool_name: &str) -> String {
    format!("{tool_name} uses {}.", format_api_list(harness_provider_apis(tool)))
}

pub(super) fn provider_compatibility_warning(api: &str, tool: &str, tool_name: &str) -> Option<String> {
    if provider_supports_tool(api, tool) {
        None
    } else {
        Some(format!(
            "{tool_name} uses {}, not {}.",
            format_api_list(harness_provider_apis(tool)),
            provider_api_label(api),
        ))
    }
}

pub(super) fn provider_requires_model(_api: &str, tool: &str) -> bool {
    matches!(tool, "kimi" | "opencode")
}

pub(super) fn effective_provider_model<'a>(
    provider_model: Option<&'a str>,
    session_model: Option<&'a str>,
) -> Option<&'a str> {
    session_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| provider_model.map(str::trim).filter(|s| !s.is_empty()))
}

pub(super) fn provider_model_warning(
    provider_model: Option<&str>,
    api: &str,
    tool: &str,
    tool_name: &str,
    session_model: Option<&str>,
) -> Option<String> {
    if !provider_requires_model(api, tool) {
        return None;
    }
    if effective_provider_model(provider_model, session_model).is_some() {
        return None;
    }
    Some(format!(
        "{tool_name} requires a model ID when using a 3rd-party provider. Set Model above or add a default model to this provider."
    ))
}

/// The machine whose 3rd-party providers the page shows, and its Add/Edit form.
pub(super) struct ProviderManager {
    pub(super) origin: String,
    pub(super) account_id: String,
    pub(super) target: String,
    pub(super) machine: String,
    pub(super) list: Value,
    pub(super) failed: bool,
    pub(super) editor: Option<ProviderEditor>,
    pub(super) busy: bool,
    /// The provider added last here, which the session form chooses on the way back.
    pub(super) added: Option<String>,
    pub(super) name: Entity<InputState>,
    pub(super) base_url: Entity<InputState>,
    pub(super) api_key: Entity<InputState>,
    pub(super) model: Entity<InputState>,
}

/// Add provider (no `id`) or Edit provider.
pub(super) struct ProviderEditor {
    pub(super) id: Option<String>,
    title: String,
    has_api_key: bool,
    pub(super) api: String,
    pub(super) skip_tls: bool,
}

impl ProviderManager {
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
            failed: false,
            editor: None,
            busy: false,
            added: None,
            name: input(cx, "Corporate gateway", 80),
            base_url: input(cx, "https://gateway.example.com/v1", 2048),
            api_key: cx.new(|cx| InputState::new(cx).masked(true).max_length(4096)),
            model: input(cx, "Optional default model ID", 200),
        }
    }

    fn shows(&self, e: &Value) -> bool {
        e["origin"] == self.origin.as_str()
            && e["accountId"] == self.account_id.as_str()
            && e["target"] == self.target.as_str()
    }

    fn scope(&self, op: &str) -> Value {
        json!({ "op": op, "origin": self.origin, "accountId": self.account_id, "target": self.target })
    }

    fn set(input: &Entity<InputState>, value: String, cx: &mut App) {
        input.update(cx, |i, cx| i.set_value_silent(value, cx));
    }

    fn form(&self, editor: &ProviderEditor, cx: &App) -> Value {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_owned();
        json!({
            "name": value(&self.name),
            "api": editor.api,
            "baseUrl": value(&self.base_url),
            "apiKey": value(&self.api_key),
            "model": value(&self.model),
            "skipTlsVerify": editor.skip_tls,
        })
    }
}

impl Workspace {
    /// Manage providers, from the session form's Provider field.
    pub(super) fn open_providers(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.form.target.is_empty() {
            return;
        }
        let machine = self.form.machine_name();
        let manager = &mut self.providers;
        manager.origin = self.form.origin.clone();
        manager.account_id = self.form.account_id.clone();
        manager.target = self.form.target.clone();
        manager.machine = machine;
        manager.list = Value::Null;
        manager.failed = false;
        manager.editor = None;
        manager.busy = false;
        manager.added = None;
        self.form.reveal.page().set_offset(point(px(0.), px(0.)));
        self.show(Page::Providers, w, cx);
        self.call(self.providers.scope("providers"));
    }

    /// Back to the session form, choosing any compatible provider added here.
    pub(super) fn close_providers(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(added) = self.providers.added.take()
            && let Some(entry) = items(&self.form.options["providers"])
                .iter()
                .find(|p| p["id"] == added.as_str())
            && (self.form.tool.is_empty()
                || provider_supports_tool(&strval(entry, "api"), &self.form.tool))
        {
            self.form.provider = added;
        }
        self.providers.editor = None;
        self.show(Page::SessionForm, w, cx);
        self.sync_tool_select(cx);
    }

    pub(super) fn handle_providers(&mut self, e: &Value, cx: &mut Context<Self>) {
        if !self.providers.shows(e) {
            return;
        }
        self.providers.list = e["providers"].clone();
        self.providers.failed = false;
        self.providers.busy = false;
        if self.form.origin == e["origin"]
            && self.form.account_id == e["accountId"]
            && self.form.target == e["target"]
            && self.form.options.is_object()
        {
            let choices: Vec<Value> = items(&e["providers"])
                .iter()
                .map(|p| json!({ "id": p["id"], "name": p["name"], "api": p["api"], "model": p["model"] }))
                .collect();
            self.form.options["providers"] = Value::Array(choices);
            self.sync_tool_select(cx);
        }
        cx.notify();
    }

    pub(super) fn handle_provider_saved(&mut self, e: &Value, cx: &mut Context<Self>) {
        if !self.providers.shows(e) {
            return;
        }
        self.providers.editor = None;
        if e["added"] == true {
            self.providers.added = Some(strval(e, "id"));
        }
        cx.notify();
    }

    pub(super) fn provider_failed(&mut self, op: &str) {
        self.providers.busy = false;
        if op == "providers" {
            self.providers.failed = true;
        }
    }

    pub(super) fn add_provider(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let manager = &mut self.providers;
        for (input, value) in [
            (&manager.name, String::new()),
            (&manager.base_url, String::new()),
            (&manager.api_key, String::new()),
            (&manager.model, String::new()),
        ] {
            ProviderManager::set(input, value, cx);
        }
        manager.api_key.update(cx, |k, cx| k.set_placeholder("sk-…", cx));
        manager.editor = Some(ProviderEditor {
            id: None,
            title: "Add a provider".into(),
            has_api_key: false,
            api: "anthropic".into(),
            skip_tls: false,
        });
        manager.name.read(cx).focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    pub(super) fn edit_provider(&mut self, provider: &Value, w: &mut Window, cx: &mut Context<Self>) {
        let manager = &mut self.providers;
        for (input, value) in [
            (&manager.name, strval(provider, "name")),
            (&manager.base_url, strval(provider, "baseUrl")),
            (&manager.api_key, String::new()),
            (&manager.model, strval(provider, "model")),
        ] {
            ProviderManager::set(input, value, cx);
        }
        let has_api_key = provider["hasApiKey"] == true;
        manager
            .api_key
            .update(cx, |k, cx| k.set_placeholder(if has_api_key { "Unchanged" } else { "sk-…" }, cx));
        manager.editor = Some(ProviderEditor {
            id: Some(strval(provider, "id")),
            title: format!("Edit {}", strval(provider, "name")),
            has_api_key,
            api: strval(provider, "api"),
            skip_tls: provider["skipTlsVerify"] == true,
        });
        manager.name.read(cx).focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    pub(super) fn set_provider_api(&mut self, api: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.providers.editor.as_mut() {
            editor.api = api.to_owned();
            cx.notify();
        }
    }

    pub(super) fn save_provider(&mut self, cx: &mut Context<Self>) {
        let manager = &self.providers;
        let Some(editor) = manager.editor.as_ref().filter(|_| !manager.busy) else {
            return;
        };
        let mut save = manager.scope("saveProvider");
        save["form"] = manager.form(editor, cx);
        if let Some(id) = &editor.id {
            save["id"] = json!(id);
        }
        self.providers.busy = true;
        self.call(save);
        cx.notify();
    }

    pub(super) fn remove_provider(&mut self, id: String, name: String, w: &mut Window, cx: &mut Context<Self>) {
        confirm(
            &format!("Remove {name}?"),
            "Sessions can no longer choose it. A provider that a session uses cannot be removed.",
            ["Cancel", "Remove provider"],
            w,
            cx,
            move |s, _, cx| {
                let mut remove = s.providers.scope("removeProvider");
                remove["id"] = json!(id);
                s.providers.busy = true;
                s.call(remove);
                cx.notify();
            },
        );
    }

    pub(super) fn providers_view(&self, cx: &Context<Self>) -> Div {
        let manager = &self.providers;
        let machine = if manager.machine.is_empty() {
            "This machine".to_owned()
        } else {
            manager.machine.clone()
        };
        let header = col()
            .gap(px(4.))
            .child(text("PROVIDERS", 10., 0x808080).font_weight(FontWeight::SEMIBOLD))
            .child(text(machine.clone(), 26., 0xfafafa).font_weight(FontWeight::SEMIBOLD))
            .child(text(
                "Stored owner-only on this machine. A session set to a provider routes its coding tool to that endpoint.",
                12.5,
                0x888888,
            ));
        let page = col().w_full().gap(px(16.)).child(header);
        if let Some(editor) = &manager.editor {
            return page.child(self.provider_editor_view(editor, cx));
        }

        let mut list = card().child(self.provider_server_row()).child(card_divider());
        let providers = items(&manager.list);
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
                    "Could not load the providers."
                } else {
                    "Loading providers…"
                },
                12.5,
                0x9a9a9a,
            )));
        } else if providers.is_empty() {
            list = list.child(
                col().px(px(16.)).py(px(14.)).child(text(
                    format!("No 3rd-party providers on {machine} yet. Sessions use tool defaults."),
                    12.5,
                    0x9a9a9a,
                )),
            );
        }
        for (index, provider) in providers.iter().enumerate() {
            if index > 0 {
                list = list.child(card_divider());
            }
            let id = strval(provider, "id");
            let name = strval(provider, "name");
            let (remove_id, remove_name) = (id.clone(), name.clone());
            let edited = provider.clone();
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
                            .child(text(strval(provider, "summary"), 11.5, 0x8a8a8a)),
                    )
                    .child(
                        Button::icon(SharedString::from(format!("edit-provider-{id}")), LucideIcon::Pencil)
                            .ghost()
                            .tooltip_text(format!("Edit {name}"))
                            .disabled(manager.busy)
                            .on_click(cx.listener(move |s, _, w, cx| s.edit_provider(&edited, w, cx))),
                    )
                    .child(
                        Button::icon(SharedString::from(format!("remove-provider-{id}")), LucideIcon::Trash)
                            .ghost()
                            .tooltip_text(format!("Remove {name}"))
                            .disabled(manager.busy)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.remove_provider(remove_id.clone(), remove_name.clone(), w, cx)
                            })),
                    ),
            );
        }
        let mut actions = row().gap(px(12.)).child(
            Button::new("add-provider")
                .primary()
                .leading_icon(LucideIcon::Plus)
                .label("Add provider")
                .disabled(manager.list.is_null() || manager.busy)
                .on_click(cx.listener(|s, _, w, cx| s.add_provider(w, cx))),
        );
        if manager.failed {
            actions = actions.child(subtle_action(
                "retry-providers",
                LucideIcon::RefreshCw,
                "Try again",
                false,
                cx,
                |s, _, cx| {
                    s.providers.failed = false;
                    s.call(s.providers.scope("providers"));
                    cx.notify();
                },
            ));
        }
        page.child(list).child(actions)
    }

    fn provider_server_row(&self) -> Div {
        row()
            .px(px(16.))
            .py(px(10.))
            .gap(px(8.))
            .child(
                lucide_icon(LucideIcon::Server)
                    .size(px(13.))
                    .text_color(rgb(0x7c7c7c)),
            )
            .child(text(
                self.server_label(&self.providers.origin).to_owned(),
                12.,
                0x9a9a9a,
            ))
    }

    fn provider_editor_view(&self, editor: &ProviderEditor, cx: &Context<Self>) -> Div {
        let manager = &self.providers;
        let hint = |s: &'static str| text(s, 11.5, 0x7e7e7e);
        let section = || col().gap(px(7.)).p(px(16.));
        let mut api_group = button_group();
        for &(value, label) in PROVIDER_APIS {
            api_group = api_group.child(
                Button::new(SharedString::from(format!("provider-api-{value}")))
                    .secondary()
                    .label(label)
                    .selected(editor.api == value)
                    .on_click(cx.listener(move |s, _, _, cx| s.set_provider_api(value, cx))),
            );
        }
        let form = card()
            .child(self.provider_server_row())
            .child(card_divider())
            .child(section().child(text(editor.title.clone(), 15., 0xf2f2f2).font_weight(FontWeight::SEMIBOLD)))
            .child(card_divider())
            .child(section().child(field_label("Name")).child(field(&manager.name)))
            .child(card_divider())
            .child(
                section()
                    .child(field_label("API protocol"))
                    .child(row().child(api_group))
                    .child(hint(
                        "Match the endpoint’s native protocol. Claude uses Anthropic. Codex and Nex use OpenAI Responses. Other tools support multiple protocols.",
                    )),
            )
            .child(card_divider())
            .child(
                section()
                    .child(field_label("Base URL"))
                    .child(mono_field(&manager.base_url))
                    .child(
                        checkbox("provider-skip-tls", editor.skip_tls)
                            .label("Skip TLS certificate verification")
                            .on_change(cx.listener(|s, checked: &bool, _, cx| {
                                if let Some(editor) = s.providers.editor.as_mut() {
                                    editor.skip_tls = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(card_divider())
            .child(
                section()
                    .child(field_label("API token"))
                    .child(field(&manager.api_key))
                    .children(editor.has_api_key.then(|| hint("Leave blank to keep the stored token."))),
            )
            .child(card_divider())
            .child(
                section()
                    .child(field_label("Default model (optional)"))
                    .child(mono_field(&manager.model))
                    .child(hint("Used when a session does not set its own model.")),
            );
        let adding = editor.id.is_none();
        let footer = row()
            .gap(px(12.))
            .child(
                Button::new("save-provider")
                    .primary()
                    .label(match (adding, manager.busy) {
                        (_, true) => "Saving…",
                        (true, false) => "Add provider",
                        (false, false) => "Save",
                    })
                    .disabled(manager.busy)
                    .on_click(cx.listener(|s, _, _, cx| s.save_provider(cx))),
            )
            .child(
                Button::new("cancel-provider")
                    .secondary()
                    .label("Cancel")
                    .disabled(manager.busy)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.providers.editor = None;
                        cx.notify();
                    })),
            );
        col().gap(px(16.)).child(form).child(footer)
    }
}

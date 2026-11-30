use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

pub(super) const HARNESSES: &[(&str, &str, &str)] = &[
    ("claude", "Claude Code", "claude"),
    ("codex", "Codex", "codex"),
    ("kimi", "Kimi Code", "kimi"),
    ("antigravity", "Antigravity CLI", "agy"),
    ("pi", "Pi", "pi"),
    ("omp", "omp", "omp"),
    ("nex", "Nex", "nex"),
];

// Limits of the session settings (shared/schemas.ts); the helper checks every field
// with the web's own checks (shared/sessionSettings.ts) before anything is sent.
const MAX_ENV_VARS: usize = 32;
const MAX_ARGS_LEN: usize = 8192;
const MAX_ENV_KEY_LEN: usize = 128;
const MAX_ENV_VAL_LEN: usize = 4096;
const MAX_INSTRUCTIONS_LEN: usize = 32_000;
const MAX_CHOICE_LEN: usize = 200;
const MAX_CONVERSATION_LEN: usize = 128;

pub(super) fn harness_label(id: &str) -> &str {
    HARNESSES
        .iter()
        .find_map(|&(key, label, _)| (key == id).then_some(label))
        .unwrap_or(id)
}

fn server_key(origin: &str, account_id: &str) -> String {
    format!("{origin}\0{account_id}")
}

fn parse_server_key(key: &str) -> Option<(String, String)> {
    let (origin, account_id) = key.split_once('\0')?;
    Some((origin.to_owned(), account_id.to_owned()))
}

fn valid_remote_dir_query(path: &str) -> bool {
    (path.is_empty() || path == "~" || path.starts_with("~/") || path.starts_with('/'))
        && !path.chars().any(|c| (c as u32) < 32 || c as u32 == 127)
}

fn field_label(label: &'static str) -> Div {
    div()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(0xd4d4d4))
        .child(label)
}

fn subtle_action(
    id: impl Into<ElementId>,
    symbol: LucideIcon,
    label: &'static str,
    trailing: bool,
    cx: &Context<Workspace>,
    action: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Stateful<Div> {
    let glyph = lucide_icon(symbol).size(px(12.));
    let base = div()
        .id(id)
        .role(gpui::accesskit::Role::Button)
        .focusable()
        .tab_stop(true)
        .focus_visible(|s| s.border_color(rgb(0x888888)))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .px(px(9.))
        .py(px(4.))
        .rounded(px(7.))
        .border_1()
        .border_color(rgb(0x2e2e2e))
        .bg(rgb(0x161616))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(0xd4d4d4))
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgb(0x242424))
                .border_color(rgb(0x454545))
                .text_color(rgb(0xffffff))
        })
        .on_click(cx.listener(move |s, _, w, cx| action(s, w, cx)));
    if trailing {
        base.child(label).child(glyph)
    } else {
        base.child(glyph).child(label)
    }
}

fn warning_banner(
    button_id: &'static str,
    message: impl Into<SharedString>,
    url: String,
    cx: &Context<Workspace>,
) -> Div {
    row()
        .w_full()
        .justify_between()
        .gap(px(12.))
        .p(px(10.))
        .rounded(px(8.))
        .bg(rgb(0x1f190e))
        .border_1()
        .border_color(rgb(0x4a3816))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .text_color(rgb(0xfcd34d))
                .child(message.into()),
        )
        .child(subtle_action(
            button_id,
            LucideIcon::ExternalLink,
            "Open machine",
            true,
            cx,
            move |_, _, cx| cx.open_url(&url),
        ))
}

fn styled_select<T: Clone + PartialEq + 'static>(state: &Entity<ComboBoxState<T>>) -> ComboBox<T> {
    combo_box(state).rounded(px(8.))
}

fn mono_field(state: &Entity<InputState>) -> Input {
    field(state)
        .font_family(crate::terminal::FAMILY)
        .text_size(px(12.5))
}

struct EnvRow {
    id: u64,
    name: Entity<InputState>,
    value: Entity<InputState>,
}

type DirReply = async_channel::Sender<Result<PathSuggestions, SharedString>>;

/// The session Edit session is changing.
pub(super) struct Editing {
    /// The pane showing it; the helper finds the session from the pane.
    pub(super) pane: Id,
    /// Its settings have arrived and fill the form.
    pub(super) loaded: bool,
    /// Its coding tool, offered even when the machine no longer reports it installed.
    tool: String,
    /// The conversation each coding tool would resume in this session, for switching tools.
    conversations: Value,
}

/// One form for New session and Edit session, as the web's two dialogs share their fields.
pub(super) struct SessionForm {
    pub(super) origin: String,
    pub(super) account_id: String,
    pub(super) target: String,
    pub(super) tool: String,
    pub(super) targets: Value,
    pub(super) options: Value,
    /// Creating or saving, until the helper answers.
    pub(super) busy: bool,
    /// The session being edited; None while creating one.
    pub(super) editing: Option<Editing>,
    pub(super) name: Entity<InputState>,
    server_select: Entity<ComboBoxState<String>>,
    machine_select: Entity<ComboBoxState<String>>,
    tool_select: Entity<ComboBoxState<String>>,
    directory: Entity<PathInputState>,
    pending_dirs: Rc<RefCell<HashMap<u64, DirReply>>>,
    create_directory: bool,
    conversation: Entity<InputState>,
    delivery_auto: bool,
    launch_open: bool,
    instructions: Entity<TextBoxState>,
    model: Entity<InputState>,
    mode: Entity<InputState>,
    servers: Entity<TextBoxState>,
    args: Entity<InputState>,
    env_rows: Vec<EnvRow>,
    next_env_id: u64,
    _subscriptions: [Subscription; 5],
}

impl SessionForm {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| InputState::new(cx).placeholder("Refactor billing"));
        let name_sub = cx.subscribe_in(
            &name,
            w,
            |s: &mut Workspace, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::Submit(_)) && s.page == Page::SessionForm {
                    s.submit(w, cx);
                }
            },
        );

        let server_select = cx.new(|cx| {
            ComboBoxState::new(Vec::new(), cx)
                .placeholder("Search or select a server…")
                .empty_message("No matching servers.")
                .clearable(false)
                .disabled(true)
        });
        let server_sub = cx.subscribe(
            &server_select,
            |s: &mut Workspace, _, event: &ComboBoxEvent<String>, cx| {
                if let ComboBoxEvent::Change(values) = event
                    && let Some(key) = values.first()
                    && let Some((origin, account_id)) = parse_server_key(key)
                    && (s.form.origin != origin || s.form.account_id != account_id)
                {
                    s.switch_create_server(origin, account_id, cx);
                }
            },
        );

        let machine_select = cx.new(|cx| {
            ComboBoxState::new(Vec::new(), cx)
                .placeholder("Loading machines…")
                .empty_message("No matching machines.")
                .clearable(false)
                .disabled(true)
        });
        let machine_sub = cx.subscribe(
            &machine_select,
            |s: &mut Workspace, _, event: &ComboBoxEvent<String>, cx| {
                if let ComboBoxEvent::Change(values) = event
                    && let Some(id) = values.first()
                    && s.form.target != *id
                {
                    s.select_target(id.clone(), cx);
                    cx.notify();
                }
            },
        );

        let tool_select = cx.new(|cx| {
            ComboBoxState::new(Vec::new(), cx)
                .placeholder("Select a machine first")
                .empty_message("No matching coding tools.")
                .clearable(false)
                .disabled(true)
        });
        let tool_sub = cx.subscribe(
            &tool_select,
            |s: &mut Workspace, _, event: &ComboBoxEvent<String>, cx| {
                if let ComboBoxEvent::Change(values) = event {
                    let next = values.first().cloned().unwrap_or_default();
                    if s.form.tool != next {
                        s.form.tool = next;
                        s.form.follow_tool_conversation(cx);
                        cx.notify();
                    }
                }
            },
        );

        let pending_dirs: Rc<RefCell<HashMap<u64, DirReply>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let dir_req_seq = Cell::new(0u64);
        let weak = cx.entity().downgrade();
        let pending_for_loader = pending_dirs.clone();
        let dir_source = PathSource::async_loader(move |prefix, cx| {
            let prefix = prefix.to_owned();
            let req_id = dir_req_seq.get().wrapping_add(1);
            dir_req_seq.set(req_id);
            let (tx, rx) = async_channel::bounded(1);
            pending_for_loader.borrow_mut().insert(req_id, tx);
            let dispatched = weak
                .upgrade()
                .map(|entity| {
                    let s = entity.read(cx);
                    if s.form.origin.is_empty()
                        || s.form.account_id.is_empty()
                        || s.form.target.is_empty()
                        || s.bridge.is_none()
                    {
                        return false;
                    }
                    s.call(json!({
                        "op": "directories",
                        "id": req_id,
                        "origin": s.form.origin,
                        "accountId": s.form.account_id,
                        "target": s.form.target,
                        "path": prefix,
                    }));
                    true
                })
                .unwrap_or(false);
            let pending_cleanup = pending_for_loader.clone();
            cx.foreground_executor().spawn(async move {
                if !dispatched {
                    pending_cleanup.borrow_mut().remove(&req_id);
                    return Ok(PathSuggestions::empty());
                }
                let result = rx
                    .recv()
                    .await
                    .unwrap_or_else(|_| Ok(PathSuggestions::empty()));
                pending_cleanup.borrow_mut().remove(&req_id);
                result
            })
        })
        .debounce(Duration::from_millis(220));

        let directory = cx.new(|cx| {
            PathInputState::new(dir_source, cx)
                .placeholder("~/dev/project or /path/to/project")
                .loading_message("Looking up directories on the machine…")
                .empty_message(Some(
                    "No matching directories. You can still enter a new path.".into(),
                ))
                .truncated_message("Showing first 50 matches. Keep typing to narrow.")
                .hint_message(Some(
                    "↑/↓ and Enter to select · Tab completes a match or prefix".into(),
                ))
                .query_filter(valid_remote_dir_query)
                .disabled(true)
        });
        let dir_sub = cx.subscribe(
            &directory,
            |s: &mut Workspace, _, event: &PathInputEvent, cx| {
                if matches!(event, PathInputEvent::Submit(_)) && s.page == Page::SessionForm {
                    s.submit_session_form(cx);
                }
            },
        );

        let args = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("--verbose")
                .max_length(MAX_ARGS_LEN)
        });
        let conversation = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("Auto: start a fresh conversation")
                .max_length(MAX_CONVERSATION_LEN)
        });
        let instructions = cx.new(|cx| {
            TextBoxState::new(cx)
                .placeholder("Optional. A role or rules for this session, e.g. “You review pull requests. Be concise.”")
                .auto_grow(3, 10)
                .max_length(MAX_INSTRUCTIONS_LEN)
        });
        let model = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("Tool default")
                .max_length(MAX_CHOICE_LEN)
        });
        let mode = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("Tool default")
                .max_length(MAX_CHOICE_LEN)
        });
        let servers = cx.new(|cx| {
            TextBoxState::new(cx)
                .placeholder(r#"{ "docs": { "type": "http", "url": "https://example.com/mcp" } }"#)
                .auto_grow(2, 14)
        });

        Self {
            origin: String::new(),
            account_id: String::new(),
            target: String::new(),
            tool: String::new(),
            targets: Value::Null,
            options: Value::Null,
            busy: false,
            editing: None,
            name,
            server_select,
            machine_select,
            tool_select,
            directory,
            pending_dirs,
            create_directory: false,
            conversation,
            delivery_auto: true,
            launch_open: false,
            instructions,
            model,
            mode,
            servers,
            args,
            env_rows: Vec::new(),
            next_env_id: 1,
            _subscriptions: [name_sub, server_sub, machine_sub, tool_sub, dir_sub],
        }
    }

    pub(super) fn any_open(&self, cx: &App) -> bool {
        self.server_select.read(cx).is_open()
            || self.machine_select.read(cx).is_open()
            || self.tool_select.read(cx).is_open()
            || self.directory.read(cx).is_open()
    }

    /// A field that uses Enter itself is focused: a select, the directory, or a multi-line field.
    pub(super) fn any_focused(&self, w: &Window, cx: &App) -> bool {
        self.server_select.focus_handle(cx).is_focused(w)
            || self.machine_select.focus_handle(cx).is_focused(w)
            || self.tool_select.focus_handle(cx).is_focused(w)
            || self.directory.focus_handle(cx).is_focused(w)
            || self.instructions.focus_handle(cx).is_focused(w)
            || self.servers.focus_handle(cx).is_focused(w)
    }

    pub(super) fn close_all(&self, cx: &mut App) {
        self.server_select.update(cx, |s, cx| s.close_menu(cx));
        self.machine_select.update(cx, |s, cx| s.close_menu(cx));
        self.tool_select.update(cx, |s, cx| s.close_menu(cx));
        self.directory.update(cx, |s, cx| s.close_suggestions(cx));
    }

    pub(super) fn cancel_directory_lookups(&self, disabled: bool, cx: &mut App) {
        self.pending_dirs.borrow_mut().clear();
        self.directory.update(cx, |dir, cx| {
            dir.close_suggestions(cx);
            dir.set_disabled(disabled, cx);
        });
    }

    fn reset_inputs(&mut self, cx: &mut App) {
        self.directory
            .update(cx, |d, cx| d.set_value_silent("", cx));
        for input in [&self.args, &self.model, &self.mode, &self.conversation] {
            input.update(cx, |i, cx| i.set_value_silent("", cx));
        }
        for text in [&self.instructions, &self.servers] {
            text.update(cx, |t, cx| t.set_value_silent("", cx));
        }
        self.create_directory = false;
        self.delivery_auto = true;
        self.launch_open = false;
        self.env_rows.clear();
    }

    /// Empty every field, for a form that starts over.
    fn clear(&mut self, cx: &mut App) {
        self.name.update(cx, |n, cx| n.set_value_silent("", cx));
        self.reset_inputs(cx);
    }

    /// Fill the form with a session's settings, as the helper sends them (`sessionSettings`).
    pub(super) fn load(&mut self, e: &Value, cx: &mut Context<Workspace>) {
        self.origin = strval(e, "origin");
        self.account_id = strval(e, "accountId");
        self.target = strval(e, "target");
        self.tool = strval(e, "tool");
        self.options = Value::Null;
        self.clear(cx);
        let set = |input: &Entity<InputState>, value: &Value, cx: &mut App| {
            let value = value.as_str().unwrap_or_default().to_owned();
            input.update(cx, |i, cx| i.set_value_silent(value, cx));
        };
        set(&self.name, &e["name"], cx);
        set(&self.conversation, &e["conversation"], cx);
        let draft = &e["draft"];
        set(&self.model, &draft["model"], cx);
        set(&self.mode, &draft["mode"], cx);
        set(&self.args, &draft["args"], cx);
        let root_dir = strval(e, "rootDir");
        self.directory
            .update(cx, |d, cx| d.set_value_silent(root_dir, cx));
        for (text, key) in [
            (&self.instructions, "instructions"),
            (&self.servers, "servers"),
        ] {
            let value = strval(draft, key);
            text.update(cx, |t, cx| t.set_value_silent(value, cx));
        }
        for variable in items(&draft["env"]) {
            self.push_env(&strval(variable, "name"), &strval(variable, "value"), cx);
        }
        self.delivery_auto = e["delivery"] != "manual";
        // Open when something in it is set, as the web's disclosure does.
        self.launch_open = self.configured_launch_summary(cx).is_some();
        if let Some(editing) = self.editing.as_mut() {
            editing.loaded = true;
            editing.tool = self.tool.clone();
            editing.conversations = e["conversations"].clone();
        }
    }

    /// Switching coding tool in Edit session resumes what that tool last had in this session.
    fn follow_tool_conversation(&self, cx: &mut App) {
        if let Some(editing) = &self.editing {
            let conversation = strval(&editing.conversations, &self.tool);
            self.conversation
                .update(cx, |c, cx| c.set_value_silent(conversation, cx));
        }
    }

    /// The form as the helper reads it: fields as typed and a launch draft
    /// (`SessionForm` in desktop/src/helper-protocol.ts).
    fn wire(&self, cx: &App) -> Value {
        let env: Vec<Value> = self
            .env_rows
            .iter()
            .map(|r| (r.name.read(cx).value().trim(), r.value.read(cx).value()))
            .filter(|(name, value)| !name.is_empty() || !value.is_empty())
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        json!({
            "name": self.name.read(cx).value(),
            "tool": self.tool,
            "rootDir": self.directory.read(cx).value(cx),
            "draft": {
                "instructions": self.instructions.read(cx).value(),
                "model": self.model.read(cx).value(),
                "mode": self.mode.read(cx).value(),
                "servers": self.servers.read(cx).value(),
                "args": self.args.read(cx).value(),
                "env": env,
            },
        })
    }

    fn add_env_row(&mut self, cx: &mut Context<Workspace>) {
        if self.env_rows.len() >= MAX_ENV_VARS {
            return;
        }
        let id = self.next_env_id;
        self.next_env_id += 1;
        let name = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("NAME")
                .max_length(MAX_ENV_KEY_LEN)
        });
        let value = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("value")
                .max_length(MAX_ENV_VAL_LEN)
        });
        self.env_rows.push(EnvRow { id, name, value });
        self.launch_open = true;
    }

    fn remove_env_row(&mut self, id: u64) {
        self.env_rows.retain(|row| row.id != id);
    }

    fn configured_launch_summary(&self, cx: &App) -> Option<String> {
        let set = |value: &str| !value.trim().is_empty();
        let env_count = self
            .env_rows
            .iter()
            .filter(|r| {
                !r.name.read(cx).value().trim().is_empty() || !r.value.read(cx).value().is_empty()
            })
            .count();
        let mut parts: Vec<String> = [
            (set(self.instructions.read(cx).value()), "Instructions"),
            (
                set(self.model.read(cx).value()) || set(self.mode.read(cx).value()),
                "Model",
            ),
            (set(self.servers.read(cx).value()), "MCP servers"),
            (set(self.args.read(cx).value()), "Custom args"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, label)| label.to_owned())
        .collect();
        if env_count > 0 {
            parts.push(format!("{env_count} env"));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn select_tool(&self, id: &str, cx: &mut App) {
        let value = id.to_owned();
        self.tool_select
            .update(cx, |s, cx| s.select_value(value, cx));
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn open_tool_menu(&self, w: &mut Window, cx: &mut App) {
        self.tool_select.update(cx, |s, cx| s.open_menu(w, cx));
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn set_directory_silent(&self, value: &str, cx: &mut App) {
        self.directory
            .update(cx, |d, cx| d.set_value_silent(value, cx));
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn open_directory_suggestions(&self, cx: &mut App) {
        self.directory.update(cx, |d, cx| d.open_suggestions(cx));
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn directory_entries(&self, cx: &App) -> Vec<String> {
        self.directory
            .read(cx)
            .entries()
            .iter()
            .map(|e| e.path.to_string())
            .collect()
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn conversation_value(&self, cx: &App) -> String {
        self.conversation.read(cx).value().to_owned()
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn set_args_silent(&self, value: &str, cx: &mut App) {
        self.args.update(cx, |a, cx| a.set_value_silent(value, cx));
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn set_create_directory(&mut self, create: bool) {
        self.create_directory = create;
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn clear_env(&mut self) {
        self.env_rows.clear();
    }

    pub(super) fn push_env(&mut self, key: &str, val: &str, cx: &mut Context<Workspace>) {
        self.add_env_row(cx);
        if let Some(row) = self.env_rows.last() {
            row.name.update(cx, |i, cx| i.set_value_silent(key, cx));
            row.value.update(cx, |i, cx| i.set_value_silent(val, cx));
        }
    }
}

fn tool_option(id: &str, label: &str, cmd: &str, available: bool) -> ComboBoxOption<String> {
    let mut opt = ComboBoxOption::new(id.to_owned(), label.to_owned()).keywords([id, cmd]);
    if let Some(mark) = AgentMark::get(Some(id)) {
        opt = opt.leading(move |_, _| mark.icon(15.));
    } else {
        opt = opt.icon(if available {
            LucideIcon::Terminal
        } else {
            LucideIcon::Download
        });
    }
    if available {
        opt.group("Available")
    } else {
        opt.description("Not installed. Set it up on the machine page.")
            .group("Not installed")
            .disabled(true)
    }
}

impl Workspace {
    pub(super) fn handle_directory_suggestions(&mut self, e: Value) {
        let Some(req_id) = e["id"].as_u64() else {
            return;
        };
        let Some(tx) = self.form.pending_dirs.borrow_mut().remove(&req_id) else {
            return;
        };
        if self.form.origin != e["origin"]
            || self.form.account_id != e["accountId"]
            || self.form.target != e["target"]
        {
            return;
        }
        let reply = if let Some(err) = e["error"].as_str() {
            Err(SharedString::from(err.to_owned()))
        } else {
            let entries: Vec<PathEntry> = items(&e["directories"])
                .iter()
                .filter_map(Value::as_str)
                .map(PathEntry::dir)
                .collect();
            let truncated = e["truncated"] == true;
            Ok(PathSuggestions::new(entries).truncated(truncated))
        };
        let _ = tx.try_send(reply);
    }

    pub(super) fn sync_server_select(&mut self, cx: &mut Context<Self>) {
        let servers = self.creatable_accounts();
        let options: Vec<ComboBoxOption<String>> = servers
            .iter()
            .map(|(origin, account_id)| {
                let display = picker::display_server(origin).to_owned();
                let mut opt = ComboBoxOption::new(server_key(origin, account_id), display)
                    .icon(LucideIcon::Globe)
                    .keywords([origin.as_str()]);
                if origin != picker::display_server(origin) {
                    opt = opt.description(origin.clone());
                }
                opt
            })
            .collect();
        let selected = (!self.form.origin.is_empty())
            .then(|| server_key(&self.form.origin, &self.form.account_id));
        let disabled = options.is_empty();
        self.form.server_select.update(cx, |cb, cx| {
            cb.set_options(options, cx);
            cb.set_values_silent(selected, cx);
            cb.set_disabled(disabled, cx);
        });
    }

    pub(super) fn sync_machine_select(&mut self, cx: &mut Context<Self>) {
        let loading = self.form.targets.is_null() && self.message.is_empty();
        let target_list = items(&self.form.targets);
        let options: Vec<ComboBoxOption<String>> = target_list
            .iter()
            .map(|t| {
                let id = strval(t, "id");
                let name = strval(t, "name");
                ComboBoxOption::new(id, name).icon(LucideIcon::Server)
            })
            .collect();
        let selected = (!self.form.target.is_empty()).then(|| self.form.target.clone());
        let placeholder = if loading {
            "Loading machines…"
        } else if options.is_empty() {
            "No machines available"
        } else {
            "Search or select a machine…"
        };
        let disabled = loading || options.is_empty();
        self.form.machine_select.update(cx, |cb, cx| {
            cb.set_options(options, cx);
            cb.set_values_silent(selected, cx);
            cb.set_placeholder(placeholder, cx);
            cb.set_disabled(disabled, cx);
        });
    }

    pub(super) fn sync_tool_select(&mut self, cx: &mut Context<Self>) {
        let checking =
            !self.form.target.is_empty() && self.form.options.is_null() && self.message.is_empty();
        let failed =
            !self.form.target.is_empty() && self.form.options.is_null() && !self.message.is_empty();
        let mut available_ids: Vec<&str> = items(&self.form.options["tools"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let editing = self.form.editing.as_ref();
        if let Some(e) = editing
            && !e.tool.is_empty()
            && !available_ids.contains(&e.tool.as_str())
        {
            available_ids.insert(0, e.tool.as_str());
        }

        let mut options = Vec::new();
        if self.form.options.is_object() || editing.is_some_and(|e| e.loaded) {
            for &id in &available_ids {
                let cmd = HARNESSES
                    .iter()
                    .find_map(|&(key, _, c)| (key == id).then_some(c))
                    .unwrap_or(id);
                options.push(tool_option(id, harness_label(id), cmd, true));
            }
            for &(id, label, cmd) in HARNESSES {
                if !available_ids.contains(&id) {
                    options.push(tool_option(id, label, cmd, false));
                }
            }
        }

        let selected = (!self.form.tool.is_empty()
            && available_ids.contains(&self.form.tool.as_str()))
        .then(|| self.form.tool.clone());
        let placeholder = if self.form.target.is_empty() {
            "Select a machine first"
        } else if checking {
            "Checking installed coding tools…"
        } else if failed {
            "Could not check coding tools"
        } else if available_ids.is_empty() {
            "No coding tools installed"
        } else {
            "Search or select a coding tool…"
        };
        // Editing keeps the session's own tool selectable while the machine is checked.
        let disabled = self.form.target.is_empty()
            || (editing.is_none() && (checking || failed))
            || options.is_empty();

        self.form.tool_select.update(cx, |cb, cx| {
            cb.set_options(options, cx);
            cb.set_values_silent(selected, cx);
            cb.set_placeholder(placeholder, cx);
            cb.set_disabled(disabled, cx);
        });
    }

    pub(super) fn switch_create_server(
        &mut self,
        origin: String,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.form.origin != origin || self.form.account_id != account_id {
            self.form
                .name
                .update(cx, |s, cx| s.set_value_silent("", cx));
            self.form.reset_inputs(cx);
        }
        self.form.origin = origin;
        self.form.account_id = account_id;
        self.form.target.clear();
        self.form.tool.clear();
        self.form.targets = Value::Null;
        self.form.options = Value::Null;
        self.form.busy = false;
        self.message.clear();
        self.form.cancel_directory_lookups(true, cx);
        self.sync_server_select(cx);
        self.sync_machine_select(cx);
        self.sync_tool_select(cx);
        self.call(json!({
            "op": "targets",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
        }));
        cx.notify();
    }

    /// Save Edit session or create the new session. The helper checks the form with the
    /// web's checks and answers with an `error`, `opened` or `sessionSaved` event.
    pub(super) fn submit_session_form(&mut self, cx: &mut Context<Self>) {
        if !self.form_ready() {
            return;
        }
        let mut form = self.form.wire(cx);
        if let Some(editing) = &self.form.editing {
            let Some(pane) = self.panes.get(&editing.pane) else {
                self.message = "This session's pane is no longer open.".into();
                cx.notify();
                return;
            };
            form["conversation"] = json!(self.form.conversation.read(cx).value());
            form["delivery"] = json!(if self.form.delivery_auto {
                "auto"
            } else {
                "manual"
            });
            pane.read(cx)
                .command("saveSession", json!({ "form": form }));
            self.message = "Saving…".into();
        } else {
            form["createDirectory"] = json!(self.form.create_directory);
            self.call(json!({
                "op": "create",
                "origin": self.form.origin,
                "accountId": self.form.account_id,
                "target": self.form.target,
                "form": form,
            }));
            self.message = "Creating session…".into();
        }
        self.form.busy = true;
        cx.notify();
    }

    /// Open Edit session for a pane's session. Its settings arrive as `sessionSettings`.
    pub(super) fn open_edit_session(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        if pane.read(cx).server.is_none() {
            return;
        }
        self.form.cancel_directory_lookups(true, cx);
        self.form.clear(cx);
        self.form.busy = false;
        self.form.targets = Value::Null;
        self.form.options = Value::Null;
        self.form.editing = Some(Editing {
            pane: id,
            loaded: false,
            tool: String::new(),
            conversations: Value::Null,
        });
        self.split_at = None;
        self.show(Page::SessionForm, w, cx);
        self.message = "Loading session settings…".into();
        self.sync_tool_select(cx);
        pane.read(cx).command("editSession", json!({}));
        cx.notify();
    }

    /// The pane's session settings have arrived for Edit session.
    pub(super) fn handle_session_settings(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        if !self
            .form
            .editing
            .as_ref()
            .is_some_and(|editing| editing.pane == id)
        {
            return;
        }
        self.form.load(e, cx);
        self.message.clear();
        self.form.cancel_directory_lookups(false, cx);
        self.sync_tool_select(cx);
        // The same check New session makes, so uninstalled tools show as such.
        self.call(json!({
            "op": "options",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
            "target": self.form.target,
        }));
    }

    /// Edit session saved. A running session asks to restart when its next start would differ.
    pub(super) fn handle_session_saved(
        &mut self,
        id: Id,
        restart: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .form
            .editing
            .as_ref()
            .is_some_and(|editing| editing.pane == id)
        {
            return;
        }
        self.form.editing = None;
        self.form.busy = false;
        self.form.clear(cx);
        if self.page == Page::SessionForm {
            self.select(id, w, cx);
        }
        if !restart {
            self.show_toast(Some(id), "Session saved".into(), false, cx);
            return;
        }
        confirm(
            "Restart the coding tool now?",
            "Your changes are saved. The session keeps running with its previous settings until its coding tool restarts; restarting interrupts a turn in progress.",
            ["Later", "Restart now"],
            w,
            cx,
            move |s, _, cx| {
                if let Some(p) = s.panes.get(&id) {
                    p.read(cx).command("restartSession", json!({}));
                }
            },
        );
    }

    pub(super) fn session_form_view(&self, cx: &Context<Self>) -> Div {
        let servers = self.creatable_accounts();
        let target_list = items(&self.form.targets);
        let missing: Vec<&str> = items(&self.form.options["missing"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let available_tools: Vec<&str> = items(&self.form.options["tools"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let unavailable_count = HARNESSES
            .iter()
            .filter(|&&(id, _, _)| !available_tools.contains(&id))
            .count();
        let tool_name = if self.form.tool.is_empty() {
            "the coding tool"
        } else {
            harness_label(&self.form.tool)
        };
        let editing = self.form.editing.as_ref();
        let creating = editing.is_none();

        let (eyebrow, title, description) = match editing {
            Some(e) => (
                "EDIT SESSION",
                self.panes
                    .get(&e.pane)
                    .map(|p| p.read(cx).title.clone())
                    .unwrap_or_default(),
                "The name and message delivery change at once. Everything else applies when the coding tool next starts.",
            ),
            None => (
                "MANAGED SESSIONS",
                "New session".to_owned(),
                "Choose a machine and coding tool. Sessions keep running on the machine when you close Outpost.",
            ),
        };
        let header = col()
            .gap(px(4.))
            .child(text(eyebrow, 10., 0x808080).font_weight(FontWeight::SEMIBOLD))
            .child(text(title, 26., 0xfafafa).font_weight(FontWeight::SEMIBOLD))
            .child(text(description, 12.5, 0x888888));

        // Card 1: Destination (Server, Machine, Coding tool — all searchable selects).
        // An edited session stays on its server and machine.
        let mut target_card = card();
        if servers.len() > 1 && creating {
            target_card = target_card
                .child(
                    col()
                        .gap(px(7.))
                        .p(px(16.))
                        .child(field_label("Server"))
                        .child(styled_select(&self.form.server_select)),
                )
                .child(card_divider());
        } else if !self.form.origin.is_empty() {
            target_card = target_card
                .child(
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
                            picker::display_server(&self.form.origin).to_owned(),
                            12.,
                            0x9a9a9a,
                        )),
                )
                .child(card_divider());
        }

        let machine_section = {
            let mut body = col().gap(px(7.)).p(px(16.));
            let mut label_row = row()
                .w_full()
                .justify_between()
                .child(field_label("Machine"));
            if !self.form.origin.is_empty() && !target_list.is_empty() {
                let url = format!("{}/?add=1", self.form.origin);
                label_row = label_row.child(subtle_action(
                    "add-machine-link",
                    LucideIcon::ExternalLink,
                    "Add machine",
                    true,
                    cx,
                    move |_, _, cx| cx.open_url(&url),
                ));
            }
            body = body.child(label_row);

            if self.form.targets.is_array() && target_list.is_empty() {
                let url = format!("{}/?add=1", self.form.origin);
                body = body.child(
                    row()
                        .w_full()
                        .justify_between()
                        .gap(px(12.))
                        .p(px(12.))
                        .rounded(px(8.))
                        .bg(rgb(0x181818))
                        .border_1()
                        .border_color(rgb(0x2a2a2a))
                        .child(text("No machines on this account yet.", 12.5, 0xb0b0b0))
                        .child(control_with_icon(
                            "Add a machine",
                            LucideIcon::ExternalLink,
                            true,
                            false,
                            cx,
                            move |_, _, cx| cx.open_url(&url),
                        )),
                );
            } else {
                body = body.child(styled_select(&self.form.machine_select));
            }
            body
        };

        let tool_section = {
            let mut body = col().gap(px(8.)).p(px(16.));
            let mut label_row = row().w_full().justify_between().child(
                row().gap(px(8.)).child(field_label("Coding tool")).when(
                    !self.form.tool.is_empty() && missing.is_empty(),
                    |r| {
                        r.child(
                            row()
                                .gap(px(5.))
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(999.))
                                .bg(rgb(0x13261b))
                                .border_1()
                                .border_color(rgb(0x1f4731))
                                .child(div().size(px(6.)).rounded_full().bg(rgb(0x4ade80)))
                                .child(text("Available", 11., 0x4ade80)),
                        )
                    },
                ),
            );
            if !self.form.target.is_empty() {
                let target_id = self.form.target.clone();
                let url = format!("{}/?target={}", self.form.origin, self.form.target);
                label_row = label_row.child(
                    row()
                        .gap(px(6.))
                        .child(subtle_action(
                            "recheck-tools",
                            LucideIcon::RefreshCw,
                            "Recheck",
                            false,
                            cx,
                            move |s, _, cx| {
                                s.select_target(target_id.clone(), cx);
                                cx.notify();
                            },
                        ))
                        .child(subtle_action(
                            "manage-tools-link",
                            LucideIcon::ExternalLink,
                            "Set up tools",
                            true,
                            cx,
                            move |_, _, cx| cx.open_url(&url),
                        )),
                );
            }
            body = body
                .child(label_row)
                .child(styled_select(&self.form.tool_select));

            if !creating {
                // The session exists: only the tools matter, not whether a new one could start.
            } else if !missing.is_empty() {
                let url = format!("{}/?target={}", self.form.origin, self.form.target);
                body = body.child(warning_banner(
                    "open-machine-missing",
                    format!(
                        "Set up {} on this machine before creating a session.",
                        missing.join(", ")
                    ),
                    url,
                    cx,
                ));
            } else if self.form.options.is_object() && available_tools.is_empty() {
                let url = format!("{}/?target={}", self.form.origin, self.form.target);
                body = body.child(warning_banner(
                    "open-machine-empty",
                    "No coding tools detected on this machine yet. Set one up from its machine page.",
                    url,
                    cx,
                ));
            } else if self.form.options.is_object() && unavailable_count > 0 {
                body = body.child(text(
                    format!(
                        "{} of {} coding tools available on this machine. Unavailable tools can be installed via Set up tools.",
                        available_tools.len(),
                        HARNESSES.len()
                    ),
                    11.5,
                    0x7e7e7e,
                ));
            }
            body
        };

        if creating {
            target_card = target_card.child(machine_section).child(card_divider());
        }
        target_card = target_card.child(tool_section);

        // Card 2: Session details (Name + live-autocompleting Working directory)
        let directory_hint = text("Live machine suggestions · Tab to complete", 11.5, 0x7e7e7e);
        let mut details_card = card()
            .child(
                col()
                    .gap(px(7.))
                    .p(px(16.))
                    .child(field_label("Session name"))
                    .child(field(&self.form.name)),
            )
            .child(card_divider())
            .child(
                col()
                    .gap(px(8.))
                    .p(px(16.))
                    .child(field_label("Working directory"))
                    .child(path_input(&self.form.directory).rounded(px(8.)))
                    .child(if creating {
                        row()
                            .w_full()
                            .justify_between()
                            .gap(px(12.))
                            .child(
                                checkbox("create-directory-toggle", self.form.create_directory)
                                    .label("Create directory if it doesn't exist")
                                    .on_change(cx.listener(|s, checked: &bool, _, cx| {
                                        s.form.create_directory = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(directory_hint)
                    } else {
                        row().child(directory_hint)
                    }),
            );
        if !creating {
            details_card = details_card
                .child(card_divider())
                .child(
                    col()
                        .gap(px(7.))
                        .p(px(16.))
                        .child(field_label("Resume conversation ID"))
                        .child(mono_field(&self.form.conversation))
                        .child(text(
                            format!("The {tool_name} conversation this session continues. Clear it to start a fresh one."),
                            11.5,
                            0x7e7e7e,
                        )),
                )
                .child(card_divider())
                .child(
                    col().gap(px(4.)).p(px(16.)).child(
                        checkbox("delivery-toggle", self.form.delivery_auto)
                            .label("Type messages from other sessions into the terminal")
                            .on_change(cx.listener(|s, checked: &bool, _, cx| {
                                s.form.delivery_auto = *checked;
                                cx.notify();
                            })),
                    )
                    .child(text(
                        "When the agent is idle and you are not typing. Otherwise they wait until you choose Deliver now.",
                        11.5,
                        0x7e7e7e,
                    )),
                );
        }

        // Card 3: Collapsible Launch options (Program arguments & Environment variables)
        let launch_summary = self.form.configured_launch_summary(cx);
        let launch_open = self.form.launch_open;
        let launch_header = div()
            .id("launch-options-toggle")
            .role(gpui::accesskit::Role::Button)
            .focusable()
            .tab_stop(true)
            .focus_visible(|s| s.bg(rgb(0x1b1b1b)))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(16.))
            .py(px(12.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(0x181818)))
            .on_click(cx.listener(|s, _, _, cx| {
                s.form.launch_open = !s.form.launch_open;
                cx.notify();
            }))
            .child(
                row()
                    .gap(px(8.))
                    .child(
                        lucide_icon(if launch_open {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(px(14.))
                        .text_color(rgb(0x888888)),
                    )
                    .child(field_label("Launch options"))
                    .child(text(
                        "Instructions, model, MCP servers, arguments and environment",
                        12.,
                        0x7e7e7e,
                    )),
            )
            .when_some(launch_summary, |el, summary| {
                el.child(
                    div()
                        .px(px(7.))
                        .py(px(2.))
                        .rounded(px(999.))
                        .bg(rgb(0x1e1e1e))
                        .border_1()
                        .border_color(rgb(0x2f2f2f))
                        .text_size(px(11.))
                        .text_color(rgb(0xcfcfcf))
                        .child(summary),
                )
            });

        let mut launch_card = card().child(launch_header);
        if launch_open {
            let mut env_section = col().gap(px(8.)).p(px(16.)).child(
                row()
                    .w_full()
                    .justify_between()
                    .child(field_label("Environment variables"))
                    .child(text(
                        format!("{} / {MAX_ENV_VARS}", self.form.env_rows.len()),
                        11.5,
                        0x7e7e7e,
                    )),
            );

            for env_row in &self.form.env_rows {
                let row_id = env_row.id;
                env_section = env_section.child(
                    row()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(190.))
                                .flex_none()
                                .child(mono_field(&env_row.name)),
                        )
                        .child(text("=", 13., 0x6e6e6e))
                        .child(div().flex_1().min_w_0().child(mono_field(&env_row.value)))
                        .child(
                            div()
                                .id(("remove-env", row_id))
                                .role(gpui::accesskit::Role::Button)
                                .aria_label("Remove environment variable")
                                .focusable()
                                .tab_stop(true)
                                .focus_visible(|s| s.border_color(rgb(0x888888)))
                                .size(px(36.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(7.))
                                .border_1()
                                .border_color(rgb(0x2a2a2a))
                                .bg(rgb(0x161616))
                                .text_color(rgb(0x9a9a9a))
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(rgb(0x242424))
                                        .border_color(rgb(0x454545))
                                        .text_color(rgb(0xffffff))
                                })
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.form.remove_env_row(row_id);
                                    cx.notify();
                                }))
                                .child(lucide_icon(LucideIcon::Trash).size(px(14.))),
                        ),
                );
            }

            if self.form.env_rows.is_empty() {
                env_section = env_section.child(text(
                    "No custom environment variables configured.",
                    12.,
                    0x7e7e7e,
                ));
            }

            env_section = env_section.child(
                row().child(
                    Button::new("add-env-var")
                        .secondary()
                        .size(ComponentSize::Sm)
                        .leading_icon(LucideIcon::Plus)
                        .label("Add variable")
                        .disabled(self.form.env_rows.len() >= MAX_ENV_VARS)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.form.add_env_row(cx);
                            cx.notify();
                        })),
                ),
            );

            launch_card = launch_card
                .child(card_divider())
                .child(
                    col()
                        .gap(px(7.))
                        .p(px(16.))
                        .child(field_label("Instructions"))
                        .child(text_area(&self.form.instructions).w_full())
                        .child(text(
                            format!("Added to {tool_name}’s own instructions, where it accepts them."),
                            11.5,
                            0x7e7e7e,
                        )),
                )
                .child(card_divider())
                .child(
                    col()
                        .gap(px(7.))
                        .p(px(16.))
                        .child(
                            row()
                                .w_full()
                                .gap(px(12.))
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(7.))
                                        .child(field_label("Model"))
                                        .child(mono_field(&self.form.model)),
                                )
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(7.))
                                        .child(field_label("Agent mode in Chat"))
                                        .child(mono_field(&self.form.mode)),
                                ),
                        )
                        .child(text(
                            format!("Use the names {tool_name} accepts. Terminal sessions use the model; Chat applies both."),
                            11.5,
                            0x7e7e7e,
                        )),
                )
                .child(card_divider())
                .child(
                    col()
                        .gap(px(7.))
                        .p(px(16.))
                        .child(field_label("MCP servers"))
                        .child(
                            text_area(&self.form.servers)
                                .w_full()
                                .font_family(crate::terminal::FAMILY),
                        )
                        .child(text(
                            "A JSON object in the usual mcpServers format, added alongside Outpost’s own server.",
                            11.5,
                            0x7e7e7e,
                        )),
                )
                .child(card_divider())
                .child(
                    col()
                        .gap(px(7.))
                        .p(px(16.))
                        .child(field_label("Program arguments"))
                        .child(mono_field(&self.form.args))
                        .child(text(
                            format!(
                                "Appended to the {tool_name} command in terminals. Bash quoting and expansion apply."
                            ),
                            11.5,
                            0x7e7e7e,
                        )),
                )
                .child(card_divider())
                .child(env_section);
        }

        // Action bar (unified monochrome button UI)
        let disabled_reason = match editing {
            _ if self.form.busy => Some(if creating {
                "Creating session…"
            } else {
                "Saving…"
            }),
            Some(e) if !e.loaded => Some("Loading session settings…"),
            Some(_) => None,
            None if self.form.targets.is_null() && self.message.is_empty() => {
                Some("Loading machines…")
            }
            None if self.form.target.is_empty() => Some("Select a machine to continue."),
            None if self.form.options.is_null() && self.message.is_empty() => {
                Some("Checking installed coding tools…")
            }
            None if !missing.is_empty() => Some("Set up machine software first."),
            None if self.form.tool.is_empty() => {
                Some("Install a coding tool on this machine first.")
            }
            None => None,
        };
        let submit_label = match (creating, self.form.busy) {
            (true, true) => "Creating…",
            (true, false) => "Create and open",
            (false, true) => "Saving…",
            (false, false) => "Save",
        };
        let footer = row()
            .mt(px(6.))
            .gap(px(12.))
            .child(
                Button::new("submit-session-form")
                    .primary()
                    .label(submit_label)
                    .disabled(!self.form_ready())
                    .on_click(cx.listener(|s, _, _, cx| s.submit_session_form(cx))),
            )
            .when(!creating, |r| {
                r.child(
                    Button::new("cancel-session-form")
                        .secondary()
                        .label("Cancel")
                        .on_click(cx.listener(|s, _, w, cx| s.dismiss_page(w, cx))),
                )
            })
            .when_some(disabled_reason, |r, reason| {
                r.child(text(reason, 12., 0x808080))
            });

        col()
            .w_full()
            .gap(px(16.))
            .child(header)
            .child(target_card)
            .child(details_card)
            .child(launch_card)
            .child(footer)
    }
}

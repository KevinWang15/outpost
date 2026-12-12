use super::*;
use outpost_client::workspace::{machine_link, templates_link};
use outpost_protocol::{
    harness::HarnessId,
    template::{
        SessionTemplate, SessionTemplateEnvVar, SessionTemplateFields, SessionTemplateInput,
        extract_template_variables, render_template_fields,
    },
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

pub(super) const HARNESSES: &[(&str, &str, &str)] = &[
    ("claude", "Claude Code", "claude"),
    ("codex", "Codex", "codex"),
    ("kimi", "Kimi Code", "kimi"),
    ("antigravity", "Antigravity CLI", "agy"),
    ("pi", "Pi", "pi"),
    ("omp", "omp", "omp"),
    ("opencode", "OpenCode", "opencode"),
    ("nex", "Nex", "nex"),
];

// Limits of the session settings (shared/schemas.ts); the Outpost server checks every
// field with the web's own checks (shared/sessionSettings.ts).
const MAX_ENV_VARS: usize = 32;
const MAX_ARGS_LEN: usize = 8192;
const MAX_ENV_KEY_LEN: usize = 256;
const MAX_ENV_VAL_LEN: usize = 4096;
const MAX_INSTRUCTIONS_LEN: usize = 32_000;
const MAX_CHOICE_LEN: usize = 512;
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
    !path.contains("{{")
        && (path.is_empty()
            || path == "~"
            || path.starts_with("~/")
            || path.starts_with("~\\")
            || path.starts_with('/')
            || matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()))
        && !path.chars().any(|c| (c as u32) < 32 || c as u32 == 127)
}

pub(super) fn field_label(label: &'static str) -> Div {
    div()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(0xd4d4d4))
        .child(label)
}

pub(super) fn subtle_action(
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

pub(super) fn mono_field(state: &Entity<InputState>) -> Input {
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

/// The session a new one forks: its settings, without its conversation.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Fork {
    Loading(Id),
    Of {
        /// The source pane's number with the session service, which knows its session.
        remote: u64,
        name: String,
        /// The source's directory, which the fork's directory follows with its branch.
        root: String,
    },
}

/// What the fork forms say, the web's words (`forkDescription`, `forkBranchHint`).
const FORK_DESCRIPTION: &str =
    "A new session with the same machine, coding tool, directory and launch settings, and a fresh conversation.";
const FORK_BRANCH_HINT: &str = "Leave it empty to work in the same directory. A branch gives the fork its own Git worktree, from the source directory's current commit; uncommitted changes stay in the source.";

pub(super) use outpost_client::session::{fork_name, worktree_path};

/// A field an error named, with what it held then: the mark lasts until it changes.
pub(super) struct FieldError {
    field: String,
    message: SharedString,
    value: Value,
}

/// The red of a field an error names: its border and the words under it.
const ERROR_BORDER: u32 = 0xdc4a4a;
const ERROR_TEXT: u32 = 0xf87171;

/// The words under a field an error names, and a probe that finds it on the page.
fn field_problem_note(message: SharedString, reveal: &FieldReveal) -> Div {
    let reveal = reveal.clone();
    row()
        .relative()
        .gap(px(6.))
        .items_start()
        .child(
            lucide_icon(LucideIcon::CircleExclamationPoint)
                .size(px(13.))
                .mt(px(1.))
                .flex_none()
                .text_color(rgb(ERROR_TEXT)),
        )
        .child(text(message, 11.5, ERROR_TEXT).flex_1().min_w_0())
        .child(
            canvas(
                move |bounds, w, _| reveal.scroll_into_view(bounds, w),
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
}

/// `element` with the red border of a field an error names.
fn marked<E: Styled>(element: E, problem: &Option<SharedString>) -> E {
    if problem.is_some() {
        element.border_color(rgb(ERROR_BORDER))
    } else {
        element
    }
}

/// Scrolls the page to a marked field once, after its error window closes.
#[derive(Clone, Default)]
pub(super) struct FieldReveal {
    pending: Rc<Cell<bool>>,
    page: ScrollHandle,
}

impl FieldReveal {
    pub(super) fn page(&self) -> &ScrollHandle {
        &self.page
    }

    fn request(&self) {
        self.pending.set(true);
    }

    /// `note` is the note under the field: bring the field and its note into view.
    fn scroll_into_view(&self, note: Bounds<Pixels>, w: &mut Window) {
        if !self.pending.replace(false) {
            return;
        }
        let view = self.page.bounds();
        // The field sits above its note; keep both clear of the page edges.
        let top = note.top() - px(64.);
        if top >= view.top() && note.bottom() + px(16.) <= view.bottom() {
            return;
        }
        let mut offset = self.page.offset();
        let max = self.page.max_offset().y;
        offset.y = (offset.y + view.top() + view.size.height * 0.25 - top).clamp(-max, px(0.));
        self.page.set_offset(offset);
        w.refresh();
    }
}

/// The session Edit session is changing.
pub(super) struct Editing {
    /// The pane showing it; the session service finds the session from the pane.
    pub(super) pane: Id,
    /// Its settings have arrived and fill the form.
    pub(super) loaded: bool,
    /// Its coding tool, offered even when the machine no longer reports it installed.
    tool: String,
    /// The conversation each coding tool would resume in this session, for switching tools.
    conversations: Value,
    /// Every conversation ID each coding tool has had in this session, newest first.
    remembered: Value,
    /// The session's machine, by name.
    machine: String,
}

/// Modal overlays launched from New session's template controls.
pub(super) enum TemplateModal {
    /// Prompt the user for each auto-resolved Liquid variable in the chosen template.
    FillVariables {
        template: SessionTemplate,
        inputs: Vec<(String, Entity<InputState>)>,
        _subscriptions: Vec<Subscription>,
    },
    /// Save the current New session fields as a reusable template.
    SaveTemplate {
        name: Entity<InputState>,
        description: Entity<InputState>,
        fields: SessionTemplateFields,
        variables: Vec<String>,
        busy: bool,
        error: Option<String>,
        _subscriptions: Vec<Subscription>,
    },
}

/// One form for New session and Edit session, as the web's two dialogs share their fields.
pub(super) struct SessionForm {
    pub(super) origin: String,
    pub(super) account_id: String,
    pub(super) target: String,
    pub(super) tool: String,
    pub(super) targets: Value,
    pub(super) options: Value,
    pub(super) templates: Vec<SessionTemplate>,
    pub(super) templates_loaded: bool,
    pub(super) templates_failed: bool,
    template_select: Entity<ComboBoxState<String>>,
    pub(super) applied_template_name: Option<String>,
    pub(super) template_notice: Option<String>,
    pub(super) template_modal: Option<TemplateModal>,
    pub(super) pending_template_tool: Option<String>,
    pub(super) pending_template_proxy: Option<String>,
    pub(super) pending_template_provider: Option<String>,
    /// Creating or saving, until the session service answers.
    pub(super) busy: bool,
    /// The session being edited; None while creating one.
    pub(super) editing: Option<Editing>,
    /// A new session forked from a pane's session: the pane while its settings load,
    /// then the forked session's name for the form's title.
    pub(super) forking: Option<Fork>,
    /// A fork's optional new Git branch, and the directory last suggested for it.
    branch: Entity<InputState>,
    fork_directory: String,
    pub(super) name: Entity<InputState>,
    server_select: Entity<ComboBoxState<String>>,
    machine_select: Entity<ComboBoxState<String>>,
    tool_select: Entity<ComboBoxState<String>>,
    /// One of the machine's proxies for the coding tool, or "" for none.
    pub(super) proxy: String,
    proxy_select: Entity<ComboBoxState<String>>,
    /// One of the machine's 3rd-party providers for the coding tool, or "" for default.
    pub(super) provider: String,
    provider_select: Entity<ComboBoxState<String>>,
    directory: Entity<PathInputState>,
    pending_dirs: Rc<RefCell<HashMap<u64, DirReply>>>,
    create_directory: bool,
    conversation: Entity<InputState>,
    delivery_auto: bool,
    pub(super) launch_open: bool,
    instructions: Entity<TextBoxState>,
    model: Entity<InputState>,
    context_window: Entity<InputState>,
    reasoning_effort: Entity<InputState>,
    mode: Entity<InputState>,
    servers: Entity<TextBoxState>,
    pub(super) args: Entity<InputState>,
    env_rows: Vec<EnvRow>,
    next_env_id: u64,
    /// The field the last error named, marked until it is edited.
    pub(super) field_error: Option<FieldError>,
    pub(super) reveal: FieldReveal,
    /// Loading the server's machines, or the machine's coding tools, failed.
    pub(super) lookup_failed: bool,
    /// Edit source: the settings as one JSON document, shown in place of the fields.
    source: Entity<TextBoxState>,
    pub(super) source_open: bool,
    /// Edit session's Start command and its note, as the server words them, and the
    /// number of the latest request, so an older answer never replaces a newer one.
    pub(super) start_command: Option<(String, String)>,
    start_command_seq: u64,
    _subscriptions: Vec<Subscription>,
}

impl SessionForm {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| InputState::new(cx).placeholder("Refactor billing"));
        let branch = cx.new(|cx| InputState::new(cx).placeholder("feature/new-login").max_length(256));
        let branch_sub = cx.subscribe(&branch, |s: &mut Workspace, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change(_)) {
                s.follow_fork_branch(cx);
            }
        });
        let name_sub = cx.subscribe_in(
            &name,
            w,
            |s: &mut Workspace, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::Submit(_)) && s.page == Page::SessionForm {
                    s.submit(w, cx);
                }
            },
        );

        let template_select = cx.new(|cx| {
            ComboBoxState::new(Vec::new(), cx)
                .placeholder("Loading templates…")
                .empty_message("No matching templates.")
                .clearable(false)
                .disabled(true)
        });
        let template_sub = cx.subscribe_in(
            &template_select,
            w,
            |s: &mut Workspace, _, event: &ComboBoxEvent<String>, w, cx| {
                if let ComboBoxEvent::Change(values) = event
                    && let Some(id) = values.first()
                    && !id.is_empty()
                {
                    s.pick_template(id.clone(), w, cx);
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
                        s.sync_provider_select(cx);
                        s.form.follow_tool_conversation(cx);
                        s.request_start_command(cx);
                        cx.notify();
                    }
                }
            },
        );

        let proxy_select = cx.new(|cx| {
            ComboBoxState::new(Vec::new(), cx)
                .placeholder("No proxy · connect directly")
                .empty_message("No matching proxies.")
                .clearable(false)
        });
        let proxy_sub = cx.subscribe(
            &proxy_select,
            |s: &mut Workspace, _, event: &ComboBoxEvent<String>, cx| {
                if let ComboBoxEvent::Change(values) = event {
                    s.form.proxy = values.first().cloned().unwrap_or_default();
                    cx.notify();
                }
            },
        );

        let provider_select = cx.new(|cx| {
            ComboBoxState::new(Vec::new(), cx)
                .placeholder("Default · tool’s own provider")
                .empty_message("No matching providers.")
                .clearable(false)
        });
        let provider_sub = cx.subscribe(
            &provider_select,
            |s: &mut Workspace, _, event: &ComboBoxEvent<String>, cx| {
                if let ComboBoxEvent::Change(values) = event {
                    s.form.provider = values.first().cloned().unwrap_or_default();
                    cx.notify();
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
        let dir_sub = cx.subscribe_in(
            &directory,
            w,
            |s: &mut Workspace, _, event: &PathInputEvent, w, cx| {
                if matches!(event, PathInputEvent::Submit(_)) && s.page == Page::SessionForm {
                    s.submit_session_form(w, cx);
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
        let context_window = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("Tool default (e.g. 200k, 1M)")
                .max_length(256)
        });
        let reasoning_effort = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("Tool default (e.g. low, high, max)")
                .max_length(256)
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
        let source = cx.new(|cx| TextBoxState::new(cx).auto_grow(16, 40));
        // The Start command follows what it is made of: tool, conversation, instructions,
        // model, max context window, reasoning effort, and arguments.
        let follow = |s: &mut Workspace, _, event: &InputEvent, cx: &mut Context<Workspace>| {
            if matches!(event, InputEvent::Change(_)) {
                s.request_start_command(cx);
            }
        };
        let mut follows: Vec<Subscription> = [&conversation, &model, &context_window, &reasoning_effort, &args]
            .into_iter()
            .map(|input| cx.subscribe(input, follow))
            .collect();
        follows.push(cx.subscribe(
            &instructions,
            |s: &mut Workspace, _, event: &TextBoxEvent, cx| {
                if matches!(event, TextBoxEvent::Change(_)) {
                    s.request_start_command(cx);
                }
            },
        ));

        Self {
            origin: String::new(),
            account_id: String::new(),
            target: String::new(),
            tool: String::new(),
            targets: Value::Null,
            options: Value::Null,
            templates: Vec::new(),
            templates_loaded: false,
            templates_failed: false,
            template_select,
            applied_template_name: None,
            template_notice: None,
            template_modal: None,
            pending_template_tool: None,
            pending_template_proxy: None,
            pending_template_provider: None,
            busy: false,
            editing: None,
            forking: None,
            branch,
            fork_directory: String::new(),
            name,
            server_select,
            machine_select,
            tool_select,
            proxy: String::new(),
            proxy_select,
            provider: String::new(),
            provider_select,
            directory,
            pending_dirs,
            create_directory: false,
            conversation,
            delivery_auto: true,
            launch_open: false,
            instructions,
            model,
            context_window,
            reasoning_effort,
            mode,
            servers,
            args,
            env_rows: Vec::new(),
            next_env_id: 1,
            field_error: None,
            reveal: FieldReveal::default(),
            lookup_failed: false,
            source,
            source_open: false,
            start_command: None,
            start_command_seq: 0,
            _subscriptions: [
                name_sub,
                template_sub,
                server_sub,
                machine_sub,
                tool_sub,
                dir_sub,
                branch_sub,
                proxy_sub,
                provider_sub,
            ]
            .into_iter()
            .chain(follows)
            .collect(),
        }
    }

    pub(super) fn any_open(&self, cx: &App) -> bool {
        self.template_select.read(cx).is_open()
            || self.server_select.read(cx).is_open()
            || self.machine_select.read(cx).is_open()
            || self.tool_select.read(cx).is_open()
            || self.directory.read(cx).is_open()
    }

    /// A field that uses Enter itself is focused: a select, the directory, or a multi-line field.
    pub(super) fn any_focused(&self, w: &Window, cx: &App) -> bool {
        self.template_select.focus_handle(cx).is_focused(w)
            || self.server_select.focus_handle(cx).is_focused(w)
            || self.machine_select.focus_handle(cx).is_focused(w)
            || self.tool_select.focus_handle(cx).is_focused(w)
            || self.directory.focus_handle(cx).is_focused(w)
            || self.instructions.focus_handle(cx).is_focused(w)
            || self.servers.focus_handle(cx).is_focused(w)
    }

    pub(super) fn close_all(&self, cx: &mut App) {
        self.template_select.update(cx, |s, cx| s.close_menu(cx));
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
        self.proxy.clear();
        self.provider.clear();
        self.directory
            .update(cx, |d, cx| d.set_value_silent("", cx));
        for input in [&self.args, &self.model, &self.context_window, &self.reasoning_effort, &self.mode, &self.conversation] {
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
        self.field_error = None;
        self.applied_template_name = None;
        self.template_notice = None;
        self.template_modal = None;
        self.pending_template_tool = None;
        self.pending_template_proxy = None;
        self.pending_template_provider = None;
        self.name.update(cx, |n, cx| n.set_value_silent("", cx));
        self.branch.update(cx, |b, cx| b.set_value_silent("", cx));
        self.fork_directory.clear();
        self.reset_inputs(cx);
        self.source.update(cx, |t, cx| t.set_value_silent("", cx));
        self.source_open = false;
        self.start_command = None;
    }

    /// Capture the current form's fields as a `SessionTemplateFields` snapshot for saving.
    pub(super) fn snapshot_template_fields(&self, cx: &App) -> SessionTemplateFields {
        let env = self
            .env_rows
            .iter()
            .map(|r| (r.name.read(cx).value().trim().to_owned(), r.value.read(cx).value().to_owned()))
            .filter(|(name, value)| !name.is_empty() || !value.is_empty())
            .map(|(name, value)| SessionTemplateEnvVar { name, value })
            .collect();
        SessionTemplateFields {
            target_id: (!self.target.is_empty()).then(|| self.target.clone()),
            session_name: self.name.read(cx).value().trim().to_owned(),
            tool: HarnessId::from_str_id(&self.tool),
            root_dir: self.directory.read(cx).value(cx).trim().to_owned(),
            instructions: self.instructions.read(cx).value().to_owned(),
            model: self.model.read(cx).value().trim().to_owned(),
            context_window: self.context_window.read(cx).value().trim().to_owned(),
            reasoning_effort: self.reasoning_effort.read(cx).value().trim().to_owned(),
            mode: self.mode.read(cx).value().trim().to_owned(),
            mcp_servers: self.servers.read(cx).value().to_owned(),
            args: self.args.read(cx).value().to_owned(),
            env,
            proxy: (!self.proxy.is_empty()).then(|| self.proxy.clone()),
            provider: (!self.provider.is_empty()).then(|| self.provider.clone()),
        }
    }

    /// Fill the form with a session's settings, as the session service sends them (`sessionSettings`).
    pub(super) fn load(&mut self, e: &Value, cx: &mut Context<Workspace>) {
        self.origin = strval(e, "origin");
        self.account_id = strval(e, "accountId");
        self.target = strval(e, "target");
        self.options = Value::Null;
        self.clear(cx);
        self.fill(e, cx);
        if let Some(editing) = self.editing.as_mut() {
            editing.loaded = true;
            editing.tool = self.tool.clone();
            editing.conversations = e["conversations"].clone();
            editing.remembered = e["remembered"].clone();
            editing.machine = strval(e, "machine");
        }
    }

    /// Set the fields to settings as the server words them for the form: name, tool,
    /// directory, conversation, delivery and launch draft.
    fn fill(&mut self, e: &Value, cx: &mut Context<Workspace>) {
        self.tool = strval(e, "tool");
        let set = |input: &Entity<InputState>, value: &Value, cx: &mut App| {
            let value = value.as_str().unwrap_or_default().to_owned();
            input.update(cx, |i, cx| i.set_value_silent(value, cx));
        };
        set(&self.name, &e["name"], cx);
        set(&self.conversation, &e["conversation"], cx);
        let draft = &e["draft"];
        set(&self.model, &draft["model"], cx);
        set(&self.context_window, &draft["contextWindow"], cx);
        set(&self.reasoning_effort, &draft["reasoningEffort"], cx);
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
        self.proxy = strval(draft, "proxy");
        self.provider = strval(draft, "provider");
        self.delivery_auto = e["delivery"] != "manual";
        // Open when something in it is set, as the web's disclosure does.
        self.launch_open = self.configured_launch_summary(cx).is_some();
    }

    /// The form's machine, by name: the session's, or the one chosen from the server's.
    pub(super) fn machine_name(&self) -> String {
        match &self.editing {
            Some(editing) => editing.machine.clone(),
            None => items(&self.targets)
                .iter()
                .find(|t| t["id"].as_str() == Some(self.target.as_str()))
                .map(|t| strval(t, "name"))
                .unwrap_or_default(),
        }
    }

    /// The conversation IDs this session has had with the form's coding tool, newest first.
    pub(super) fn remembered(&self) -> Vec<String> {
        self.editing
            .as_ref()
            .map(|e| {
                items(&e.remembered[self.tool.as_str()])
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn set_conversation(&self, value: &str, cx: &mut App) {
        let value = value.to_owned();
        self.conversation
            .update(cx, |c, cx| c.set_value_silent(value, cx));
    }

    /// Switching coding tool in Edit session resumes what that tool last had in this session.
    fn follow_tool_conversation(&self, cx: &mut App) {
        if let Some(editing) = &self.editing {
            let conversation = strval(&editing.conversations, &self.tool);
            self.conversation
                .update(cx, |c, cx| c.set_value_silent(conversation, cx));
        }
    }

    /// The form as the server reads it: fields as typed and a launch draft
    /// (the `form` of a `create` command).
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
                "contextWindow": self.context_window.read(cx).value(),
                "reasoningEffort": self.reasoning_effort.read(cx).value(),
                "mode": self.mode.read(cx).value(),
                "servers": self.servers.read(cx).value(),
                "args": self.args.read(cx).value(),
                "env": env,
                "proxy": self.proxy,
                "provider": self.provider,
            },
        })
    }

    /// Edit session's form as the server reads it: the session form, with
    /// its conversation and message delivery.
    fn edit_wire(&self, cx: &App) -> Value {
        let mut form = self.wire(cx);
        form["conversation"] = json!(self.conversation.read(cx).value());
        form["delivery"] = json!(if self.delivery_auto { "auto" } else { "manual" });
        form
    }

    /// What a field holds, as the server receives it, to tell when it was edited.
    fn field_value(&self, field: &str, cx: &App) -> Value {
        let wire = self.wire(cx);
        match field {
            "name" | "tool" | "rootDir" => wire[field].clone(),
            "mcpServers" => wire["draft"]["servers"].clone(),
            "instructions" | "model" | "contextWindow" | "reasoningEffort" | "mode" | "args" | "env" | "proxy" | "provider" => {
                wire["draft"][field].clone()
            }
            "branch" => json!(self.branch.read(cx).value()),
            "conversation" => json!(self.conversation.read(cx).value()),
            _ => Value::Null,
        }
    }

    /// Mark the field an error names (`field` in the service's `error` event), or clear
    /// the mark when it names none this form shows.
    pub(super) fn mark_field(&mut self, field: Option<&str>, message: &str, cx: &App) {
        self.field_error = field.and_then(|field| {
            let value = self.field_value(field, cx);
            (!value.is_null()).then(|| FieldError {
                field: field.into(),
                message: message.to_owned().into(),
                value,
            })
        });
        if self.field_error.as_ref().is_some_and(|e| {
            matches!(
                e.field.as_str(),
                "instructions" | "model" | "contextWindow" | "reasoningEffort" | "mode" | "mcpServers" | "args" | "env"
            )
        }) {
            self.launch_open = true;
        }
    }

    /// The error marking `field`, while it still holds what it held then.
    pub(super) fn field_problem(&self, field: &str, cx: &App) -> Option<SharedString> {
        let error = self.field_error.as_ref().filter(|e| e.field == field)?;
        (self.field_value(field, cx) == error.value).then(|| error.message.clone())
    }

    /// Focus the marked field and scroll the page to it, once its error window closed.
    pub(super) fn reveal_marked_field(&self, w: &mut Window, cx: &mut App) {
        let Some(error) = &self.field_error else {
            return;
        };
        if self.field_problem(&error.field, cx).is_none() {
            return;
        }
        let focus = match error.field.as_str() {
            "name" => Some(self.name.read(cx).focus_handle(cx)),
            "tool" => Some(self.tool_select.read(cx).focus_handle(cx)),
            "rootDir" => Some(self.directory.read(cx).focus_handle(cx)),
            "branch" => Some(self.branch.read(cx).focus_handle(cx)),
            "conversation" => Some(self.conversation.read(cx).focus_handle(cx)),
            "instructions" => Some(self.instructions.read(cx).focus_handle(cx)),
            "model" => Some(self.model.read(cx).focus_handle(cx)),
            "contextWindow" => Some(self.context_window.read(cx).focus_handle(cx)),
            "reasoningEffort" => Some(self.reasoning_effort.read(cx).focus_handle(cx)),
            "mode" => Some(self.mode.read(cx).focus_handle(cx)),
            "mcpServers" => Some(self.servers.read(cx).focus_handle(cx)),
            "proxy" => Some(self.proxy_select.read(cx).focus_handle(cx)),
            "provider" => Some(self.provider_select.read(cx).focus_handle(cx)),
            "args" => Some(self.args.read(cx).focus_handle(cx)),
            "env" => self.env_rows.first().map(|r| r.name.read(cx).focus_handle(cx)),
            _ => None,
        };
        if let Some(focus) = focus {
            focus.focus(w, cx);
        }
        self.reveal.request();
        w.refresh();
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
            (set(self.context_window.read(cx).value()), "Max context"),
            (set(self.reasoning_effort.read(cx).value()), "Effort"),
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
    pub(super) fn directory_value(&self, cx: &App) -> String {
        self.directory.read(cx).value(cx).to_owned()
    }

    #[cfg(feature = "ui-tests")]
    pub(super) fn set_branch_for_test(&self, value: &str, cx: &mut App) {
        self.branch.update(cx, |b, cx| b.set_value_silent(value, cx));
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OptionsState {
    NoMachine,
    Loading,
    Failed,
    Loaded,
}

pub(super) fn options_state(
    target: &str,
    options: &Value,
    lookup_failed: bool,
    editing_unloaded: bool,
) -> OptionsState {
    if editing_unloaded {
        return OptionsState::Loading;
    }
    if target.is_empty() {
        return OptionsState::NoMachine;
    }
    if options.is_object() {
        return OptionsState::Loaded;
    }
    if lookup_failed {
        OptionsState::Failed
    } else {
        OptionsState::Loading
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
                let display = self.server_label(origin).to_owned();
                let mut opt = ComboBoxOption::new(server_key(origin, account_id), display)
                    .icon(LucideIcon::Globe)
                    .keywords([origin.as_str()]);
                if origin != self.server_label(origin) {
                    opt = opt.description(outpost_client::workspace::origin(origin).to_owned());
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
        let loading = self.form.targets.is_null() && !self.form.lookup_failed;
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

    pub(super) fn form_options_state(&self) -> OptionsState {
        let editing_unloaded = self.form.editing.as_ref().is_some_and(|e| !e.loaded)
            || matches!(self.form.forking, Some(Fork::Loading(_)));
        options_state(
            &self.form.target,
            &self.form.options,
            self.form.lookup_failed,
            editing_unloaded,
        )
    }

    /// The machine's proxies, from its options, for the Proxy field. Distinguishes
    /// loading, failed, no-machine, and empty ("none configured") states cleanly.
    pub(super) fn sync_proxy_select(&mut self, cx: &mut Context<Self>) {
        let state = self.form_options_state();
        let chosen = self.form.proxy.clone();
        let (options, selected, placeholder, disabled) = match state {
            OptionsState::NoMachine => (Vec::new(), None, "Select a machine first", true),
            OptionsState::Loading => {
                if chosen.is_empty() {
                    (Vec::new(), None, "Loading proxies…", true)
                } else {
                    (
                        vec![
                            ComboBoxOption::new(chosen.clone(), "Loading current proxy…")
                                .icon(LucideIcon::LoaderCircle),
                        ],
                        Some(chosen),
                        "Loading proxies…",
                        true,
                    )
                }
            }
            OptionsState::Failed => {
                if chosen.is_empty() {
                    (Vec::new(), None, "Could not load proxies", true)
                } else {
                    (
                        vec![
                            ComboBoxOption::new(chosen.clone(), "Current proxy (could not verify)")
                                .icon(LucideIcon::CircleExclamationPoint),
                        ],
                        Some(chosen),
                        "Could not load proxies",
                        true,
                    )
                }
            }
            OptionsState::Loaded => {
                let listed = items(&self.form.options["proxies"]);
                let mut default_opt =
                    ComboBoxOption::new(String::new(), "No proxy · connect directly")
                        .icon(LucideIcon::Globe);
                if listed.is_empty() {
                    default_opt = default_opt.description("No proxies configured on this machine");
                }
                let mut options = vec![default_opt];
                for proxy in listed {
                    options.push(
                        ComboBoxOption::new(strval(proxy, "id"), strval(proxy, "name"))
                            .icon(LucideIcon::Globe),
                    );
                }
                if !chosen.is_empty() && !listed.iter().any(|p| strval(p, "id") == chosen) {
                    options.push(
                        ComboBoxOption::new(chosen.clone(), "A removed proxy")
                            .icon(LucideIcon::CircleX),
                    );
                }
                let placeholder = if listed.is_empty() {
                    "No proxies configured"
                } else {
                    "Search or select a proxy…"
                };
                (options, Some(chosen), placeholder, false)
            }
        };
        self.form.proxy_select.update(cx, |cb, cx| {
            cb.set_options(options, cx);
            cb.set_values_silent(selected, cx);
            cb.set_placeholder(placeholder, cx);
            cb.set_disabled(disabled, cx);
        });
    }

    pub(super) fn incompatible_provider_warning(&self) -> Option<String> {
        if self.form.tool.is_empty() || self.form.provider.is_empty() {
            return None;
        }
        let api_id = items(&self.form.options["providers"])
            .iter()
            .find(|p| strval(p, "id") == self.form.provider)
            .map(|p| strval(p, "api"))?;
        let tool_name = harness_label(&self.form.tool);
        super::providers::provider_compatibility_warning(&api_id, &self.form.tool, tool_name)
    }

    pub(super) fn sync_provider_select(&mut self, cx: &mut Context<Self>) {
        let state = self.form_options_state();
        let chosen = self.form.provider.clone();
        let (options, selected, placeholder, disabled) = match state {
            OptionsState::NoMachine => (Vec::new(), None, "Select a machine first", true),
            OptionsState::Loading => {
                if chosen.is_empty() {
                    (Vec::new(), None, "Loading providers…", true)
                } else {
                    (
                        vec![
                            ComboBoxOption::new(chosen.clone(), "Loading current provider…")
                                .icon(LucideIcon::LoaderCircle),
                        ],
                        Some(chosen),
                        "Loading providers…",
                        true,
                    )
                }
            }
            OptionsState::Failed => {
                if chosen.is_empty() {
                    (Vec::new(), None, "Could not load providers", true)
                } else {
                    (
                        vec![
                            ComboBoxOption::new(
                                chosen.clone(),
                                "Current provider (could not verify)",
                            )
                            .icon(LucideIcon::CircleExclamationPoint),
                        ],
                        Some(chosen),
                        "Could not load providers",
                        true,
                    )
                }
            }
            OptionsState::Loaded => {
                let listed = items(&self.form.options["providers"]);
                let tool_name = if self.form.tool.is_empty() {
                    "the coding tool"
                } else {
                    harness_label(&self.form.tool)
                };
                let mut default_opt =
                    ComboBoxOption::new(String::new(), "Default · tool’s own provider")
                        .icon(LucideIcon::Server);
                if listed.is_empty() {
                    default_opt = default_opt
                        .description("No 3rd-party providers configured on this machine");
                }
                let mut options = vec![default_opt];
                for provider in listed {
                    let api_id = strval(provider, "api");
                    let api = super::providers::provider_api_label(&api_id);
                    let default_model = strval(provider, "model");
                    let compatible = self.form.tool.is_empty()
                        || super::providers::provider_supports_tool(&api_id, &self.form.tool);
                    let title = if default_model.is_empty() {
                        format!("{} · {api}", strval(provider, "name"))
                    } else {
                        format!("{} · {api} · {default_model}", strval(provider, "name"))
                    };
                    let mut opt = ComboBoxOption::new(strval(provider, "id"), title).icon(
                        if compatible {
                            LucideIcon::Server
                        } else {
                            LucideIcon::CircleExclamationPoint
                        },
                    );
                    if !compatible {
                        opt = opt
                            .description(format!("Incompatible with {tool_name}"))
                            .disabled(true);
                    }
                    options.push(opt);
                }
                if !chosen.is_empty() && !listed.iter().any(|p| strval(p, "id") == chosen) {
                    options.push(
                        ComboBoxOption::new(chosen.clone(), "A removed provider")
                            .icon(LucideIcon::CircleX),
                    );
                }
                let placeholder = if listed.is_empty() {
                    "No 3rd-party providers configured"
                } else {
                    "Search or select a provider…"
                };
                (options, Some(chosen), placeholder, false)
            }
        };
        self.form.provider_select.update(cx, |cb, cx| {
            cb.set_options(options, cx);
            cb.set_values_silent(selected, cx);
            cb.set_placeholder(placeholder, cx);
            cb.set_disabled(disabled, cx);
        });
    }

    pub(super) fn sync_tool_select(&mut self, cx: &mut Context<Self>) {
        self.sync_proxy_select(cx);
        self.sync_provider_select(cx);
        let pending = !self.form.target.is_empty() && self.form.options.is_null();
        let checking = pending && !self.form.lookup_failed;
        let failed = pending && self.form.lookup_failed;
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
            // Another server: no longer the forked session's settings.
            self.form.forking = None;
        }
        self.form.origin = origin;
        self.form.account_id = account_id;
        self.form.target.clear();
        self.form.tool.clear();
        self.form.targets = Value::Null;
        self.form.options = Value::Null;
        self.form.templates.clear();
        self.form.templates_loaded = false;
        self.form.templates_failed = false;
        self.form.applied_template_name = None;
        self.form.template_notice = None;
        self.form.template_modal = None;
        self.form.pending_template_tool = None;
        self.form.pending_template_proxy = None;
        self.form.pending_template_provider = None;
        self.form.lookup_failed = false;
        self.form.busy = false;
        self.message.clear();
        self.form.cancel_directory_lookups(true, cx);
        self.sync_template_select(cx);
        self.sync_server_select(cx);
        self.sync_machine_select(cx);
        self.sync_tool_select(cx);
        self.call(json!({
            "op": "targets",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
        }));
        self.call(json!({
            "op": "templates",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
        }));
        cx.notify();
    }

    /// The machine has no such directory: ask before creating it, then create the session again.
    pub(super) fn confirm_directory_creation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.form.editing.is_some() || self.page != Page::SessionForm {
            return;
        }
        let directory = self.form.directory.read(cx).value(cx).trim().to_owned();
        let machine = items(&self.form.targets)
            .iter()
            .find(|t| t["id"].as_str() == Some(self.form.target.as_str()))
            .map(|t| strval(t, "name"))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "this machine".into());
        self.message.clear();
        confirm(
            "Create the directory?",
            &format!("{directory} doesn't exist on {machine}. Create it and start the session there?"),
            ["Cancel", "Create directory"],
            w,
            cx,
            |s, w, cx| {
                s.form.create_directory = true;
                s.submit_session_form(w, cx);
            },
        );
        cx.notify();
    }

    /// Save Edit session or create the new session. The Outpost server checks the form
    /// with the web's checks, and the service answers with an `error`, `opened` or
    /// `sessionSaved` event.
    pub(super) fn submit_session_form(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.form_ready() {
            return;
        }
        if let Some(editing) = &self.form.editing {
            let Some(pane) = self.panes.get(&editing.pane) else {
                self.show_error(
                    "Could not save the session",
                    "Its terminal tab was closed. Open the session again to edit it.",
                    w,
                    cx,
                );
                return;
            };
            let mut save = json!({ "form": self.form.edit_wire(cx) });
            // From Edit source, the document is what is saved.
            if self.form.source_open {
                save["source"] = json!(self.form.source.read(cx).value());
            }
            pane.read(cx).command("saveSession", save);
        } else {
            let mut form = self.form.wire(cx);
            // Only a directory the user confirmed is new is created, and only by this request.
            form["createDirectory"] = json!(std::mem::take(&mut self.form.create_directory));
            if let Some(Fork::Of { remote, .. }) = &self.form.forking {
                let branch = self.form.branch.read(cx).value().trim().to_owned();
                form["fork"] = json!({ "pane": remote, "branch": branch });
            }
            self.call(json!({
                "op": "create",
                "origin": self.form.origin,
                "accountId": self.form.account_id,
                "target": self.form.target,
                "form": form,
            }));
        }
        self.form.busy = true;
        cx.notify();
    }

    /// New session, filled in from a pane's session: the same machine, coding tool,
    /// directory and launch settings, starting a fresh conversation. Its settings
    /// arrive as `sessionSettings`, as for Edit session.
    pub(super) fn open_fork_session(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        if pane.read(cx).server.is_none() {
            return;
        }
        self.form.cancel_directory_lookups(true, cx);
        self.form.clear(cx);
        self.form.busy = false;
        self.form.editing = None;
        self.form.forking = Some(Fork::Loading(id));
        self.form.targets = Value::Null;
        self.form.options = Value::Null;
        self.form.lookup_failed = false;
        self.form.tool.clear();
        self.split_at = None;
        self.show(Page::SessionForm, w, cx);
        self.sync_tool_select(cx);
        pane.read(cx).command("editSession", json!({}));
        cx.notify();
    }

    /// A forked session's settings have arrived: fill in New session from them.
    fn load_fork(&mut self, remote: u64, e: &Value, cx: &mut Context<Self>) {
        self.form.load(e, cx);
        let name = strval(e, "name");
        let root = strval(e, "rootDir");
        // Names the machine already has; the fork gets the first free "(fork)" name.
        let taken: Vec<String> = items(&e["taken"])
            .iter()
            .filter_map(|t| t.as_str().map(str::to_owned))
            .collect();
        let forked = fork_name(&name, &taken);
        self.form
            .name
            .update(cx, |n, cx| n.set_value_silent(forked, cx));
        self.form.fork_directory = root.clone();
        // A fork starts its own conversation; the form never sends one for a new session.
        self.form
            .conversation
            .update(cx, |c, cx| c.set_value_silent("", cx));
        self.form.forking = Some(Fork::Of { remote, name, root });
        self.message.clear();
        self.form.cancel_directory_lookups(false, cx);
        self.form.lookup_failed = false;
        self.sync_server_select(cx);
        self.sync_tool_select(cx);
        // The machine list and its coding tools, as New session checks them.
        self.call(json!({
            "op": "targets",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
        }));
        self.call(json!({
            "op": "options",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
            "target": self.form.target,
        }));
        cx.notify();
    }

    /// A fork's directory follows its branch, the source's own or a worktree beside it,
    /// until the user types one.
    pub(super) fn follow_fork_branch(&mut self, cx: &mut Context<Self>) {
        let Some(Fork::Of { root, .. }) = &self.form.forking else {
            return;
        };
        let branch = self.form.branch.read(cx).value().to_owned();
        let suggested = if branch.trim().is_empty() {
            root.clone()
        } else {
            worktree_path(root, &branch)
        };
        let current = self.form.directory.read(cx).value(cx).to_owned();
        if current == self.form.fork_directory {
            self.form.set_directory_silent(&suggested, cx);
        }
        self.form.fork_directory = suggested;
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
        self.form.forking = None;
        self.form.clear(cx);
        self.form.busy = false;
        self.form.targets = Value::Null;
        self.form.options = Value::Null;
        self.form.lookup_failed = false;
        self.form.editing = Some(Editing {
            pane: id,
            loaded: false,
            tool: String::new(),
            conversations: Value::Null,
            remembered: Value::Null,
            machine: String::new(),
        });
        self.split_at = None;
        self.show(Page::SessionForm, w, cx);
        self.sync_tool_select(cx);
        pane.read(cx).command("editSession", json!({}));
        cx.notify();
    }

    /// The pane's session settings have arrived for Edit session.
    pub(super) fn handle_session_settings(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        if self.form.forking == Some(Fork::Loading(id)) && self.page == Page::SessionForm {
            let remote = self.remote.iter().find(|(_, pane)| **pane == id).map(|(n, _)| *n);
            if let Some(remote) = remote {
                return self.load_fork(remote, e, cx);
            }
        }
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
        self.form.lookup_failed = false;
        self.sync_tool_select(cx);
        self.request_start_command(cx);
        // The same check New session makes, so uninstalled tools show as such.
        self.call(json!({
            "op": "options",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
            "target": self.form.target,
        }));
    }

    /// Edit session saved. A running session asks to restart when its next start would
    /// differ, showing what the restart runs, as the web asks.
    pub(super) fn handle_session_saved(
        &mut self,
        id: Id,
        e: &Value,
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
        if e["restart"] != true {
            self.show_toast(Some(id), "Session saved".into(), false, cx);
            return;
        }
        let working = if e["working"] == true {
            "This session is working right now; restarting will interrupt the current turn.\n\n"
        } else {
            ""
        };
        let detail = format!(
            "Your changes have been saved. This session is still running with its previous settings. Close and restart it now so the changes take effect?\n\n{working}Next start command:\n{}\n{} in {}",
            strval(e, "command"),
            strval(e, "tool"),
            strval(e, "rootDir"),
        );
        confirm(
            &format!("Restart {}?", strval(e, "name")),
            &detail,
            ["Later", "Close and restart now"],
            w,
            cx,
            move |s, _, cx| {
                if let Some(p) = s.panes.get(&id) {
                    p.read(cx).command("restartSession", json!({}));
                }
            },
        );
    }

    /// Ask for Edit session's Start command with the form as it is now.
    pub(super) fn request_start_command(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.form.editing.as_ref().filter(|e| e.loaded) else {
            return;
        };
        let Some(pane) = self.panes.get(&editing.pane) else {
            return;
        };
        if self.form.tool.is_empty() {
            return;
        }
        self.form.start_command_seq += 1;
        pane.read(cx).command(
            "startCommand",
            json!({
                "seq": self.form.start_command_seq,
                "tool": self.form.tool,
                "conversation": self.form.conversation.read(cx).value(),
                "draft": {
                    "instructions": self.form.instructions.read(cx).value(),
                    "model": self.form.model.read(cx).value(),
                    "contextWindow": self.form.context_window.read(cx).value(),
                    "reasoningEffort": self.form.reasoning_effort.read(cx).value(),
                    "args": self.form.args.read(cx).value(),
                },
            }),
        );
    }

    pub(super) fn handle_start_command(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        let current = self.form.editing.as_ref().is_some_and(|editing| editing.pane == id);
        if current && e["seq"].as_u64() == Some(self.form.start_command_seq) {
            self.form.start_command = Some((strval(e, "command"), strval(e, "note")));
            cx.notify();
        }
    }

    /// Edit source, and back to the form. The Outpost server words the document and
    /// reads it, as the web does; a document it cannot read stays open as typed.
    pub(super) fn toggle_source(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self
            .form
            .editing
            .as_ref()
            .and_then(|editing| self.panes.get(&editing.pane))
        else {
            return;
        };
        if self.form.source_open {
            let source = self.form.source.read(cx).value().to_owned();
            pane.read(cx)
                .command("readSessionSource", json!({ "source": source }));
        } else {
            pane.read(cx)
                .command("sessionSource", json!({ "form": self.form.edit_wire(cx) }));
        }
    }

    pub(super) fn handle_session_source(&mut self, id: Id, e: &Value, w: &mut Window, cx: &mut Context<Self>) {
        if !self.form.editing.as_ref().is_some_and(|editing| editing.pane == id) {
            return;
        }
        let source = strval(e, "source");
        self.form.source.update(cx, |t, cx| t.set_value_silent(source, cx));
        self.form.source_open = true;
        self.form.field_error = None;
        self.form.close_all(cx);
        self.form.source.read(cx).focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    pub(super) fn handle_session_source_read(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        if !self.form.editing.as_ref().is_some_and(|editing| editing.pane == id) {
            return;
        }
        self.form.reset_inputs(cx);
        self.form.fill(e, cx);
        self.form.source_open = false;
        self.form.field_error = None;
        self.sync_tool_select(cx);
        self.request_start_command(cx);
        cx.notify();
    }

    /// Resume one of the conversations this session has had with the form's tool.
    pub(super) fn choose_conversation(&mut self, id: &str, cx: &mut Context<Self>) {
        self.form.set_conversation(id, cx);
        self.request_start_command(cx);
        cx.notify();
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
            None => match &self.form.forking {
                Some(Fork::Of { name, .. }) => ("FORK SESSION", format!("Fork {name}"), FORK_DESCRIPTION),
                _ => (
                    "MANAGED SESSIONS",
                    "New session".to_owned(),
                    "Choose a machine and coding tool. Sessions keep running on the machine when you close Outpost.",
                ),
            },
        };
        let header = col()
            .gap(px(4.))
            .child(text(eyebrow, 10., 0x808080).font_weight(FontWeight::SEMIBOLD))
            .child(text(title, 26., 0xfafafa).font_weight(FontWeight::SEMIBOLD))
            .child(text(description, 12.5, 0x888888));

        // Card 1: Destination (Server, Machine, Coding tool — all searchable selects).
        // An edited session stays on its server and machine.
        // A fork stays on its source's server and machine, as an edited session does.
        let forking = matches!(self.form.forking, Some(Fork::Of { .. }));
        let mut target_card = card();
        if servers.len() > 1 && creating && !forking {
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
                            self.server_label(&self.form.origin).to_owned(),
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
            if !self.form.origin.is_empty() && !target_list.is_empty() && !forking {
                let url = machine_link(&self.form.origin, None);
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
                let url = machine_link(&self.form.origin, None);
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
                if forking {
                    let name = target_list
                        .iter()
                        .find(|t| t["id"].as_str() == Some(self.form.target.as_str()))
                        .map(|t| strval(t, "name"))
                        .unwrap_or_default();
                    body = body.child(text(name, 13., 0xe0e0e0));
                } else {
                    body = body.child(styled_select(&self.form.machine_select));
                }
            }
            body
        };

        let tool_section = {
            let mut body = col().gap(px(8.)).p(px(16.));
            // A missing tool has its own warning below; an installed one needs no badge.
            let mut label_row = row()
                .w_full()
                .justify_between()
                .child(field_label("Coding tool"));
            if !self.form.target.is_empty() {
                let url = machine_link(&self.form.origin, Some(&self.form.target));
                label_row = label_row.child(
                    row()
                        .gap(px(6.))
                        .child(subtle_action(
                            "recheck-tools",
                            LucideIcon::RefreshCw,
                            "Recheck",
                            false,
                            cx,
                            |s, _, cx| s.recheck_target_options(cx),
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
            let problem = self.form.field_problem("tool", cx);
            body = body
                .child(label_row)
                .child(marked(styled_select(&self.form.tool_select), &problem))
                .children(problem.map(|m| field_problem_note(m, &self.form.reveal)));
            if let Some(e) = editing.filter(|e| e.loaded && !e.tool.is_empty() && e.tool != self.form.tool) {
                let before = harness_label(&e.tool);
                body = body.child(text(
                    format!(
                        "Switching from {before} to {tool_name} preserves earlier {before} conversation IDs on this session."
                    ),
                    11.5,
                    0x7e7e7e,
                ));
            }

            let opts_state = self.form_options_state();
            if opts_state == OptionsState::Failed && !self.form.target.is_empty() {
                let url = machine_link(&self.form.origin, Some(&self.form.target));
                body = body.child(warning_banner(
                    "open-machine-check-failed",
                    "Could not inspect software on this machine. Recheck or open the machine page.",
                    url,
                    cx,
                ));
            } else if !creating {
                // The session exists: only the tools matter, not whether a new one could start.
            } else if !missing.is_empty() {
                let url = machine_link(&self.form.origin, Some(&self.form.target));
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
                let url = machine_link(&self.form.origin, Some(&self.form.target));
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
            if self.form.options.is_object() && !self.form.target.is_empty() {
                let broken = items(&self.form.options["brokenTools"]);
                let failed_installs: Vec<&Value> = items(&self.form.options["installations"])
                    .iter()
                    .filter(|j| j["status"] == "failed")
                    .collect();
                let mut sw_issues: Vec<String> = broken
                    .iter()
                    .map(|b| format!("{} is broken: {}", strval(b, "label"), strval(b, "detail")))
                    .collect();
                for job in failed_installs {
                    let err = strval(job, "error");
                    sw_issues.push(if err.is_empty() {
                        "A recent software installation failed on this machine.".to_owned()
                    } else {
                        format!("Software setup failed: {err}")
                    });
                }
                if !sw_issues.is_empty() {
                    let url = machine_link(&self.form.origin, Some(&self.form.target));
                    body = body.child(warning_banner(
                        "open-machine-software-issues",
                        sw_issues.join(" · "),
                        url,
                        cx,
                    ));
                }
            }
            body
        };

        if creating {
            target_card = target_card.child(machine_section).child(card_divider());
        }
        target_card = target_card.child(tool_section);

        // Card 2: Session details (Name + live-autocompleting Project directory)
        let directory_hint = text("Live machine suggestions · Tab to complete", 11.5, 0x7e7e7e);
        let reveal = &self.form.reveal;
        let name_problem = self.form.field_problem("name", cx);
        let directory_problem = self.form.field_problem("rootDir", cx);
        let mut details_card = card()
            .child(
                col()
                    .gap(px(7.))
                    .p(px(16.))
                    .child(field_label("Name"))
                    .child(marked(field(&self.form.name), &name_problem))
                    .children(name_problem.map(|m| field_problem_note(m, reveal)))
                    .when(!creating, |c| {
                        c.child(text(
                            "Yours to choose; it also sets the session’s @handle in chat.",
                            11.5,
                            0x7e7e7e,
                        ))
                    }),
            )
            .child(card_divider())
            .child(
                col()
                    .gap(px(8.))
                    .p(px(16.))
                    .child(field_label("Project directory"))
                    .child(marked(
                        path_input(&self.form.directory).rounded(px(8.)),
                        &directory_problem,
                    ))
                    .children(directory_problem.map(|m| field_problem_note(m, reveal)))
                    .child(row().child(directory_hint)),
            );
        if let Some(Fork::Of { .. }) = &self.form.forking {
            let branch_problem = self.form.field_problem("branch", cx);
            let current = self.form.directory.read(cx).value(cx).to_owned();
            let chosen = current != self.form.fork_directory;
            details_card = details_card.child(card_divider()).child(
                col()
                    .gap(px(7.))
                    .p(px(16.))
                    .child(field_label("New Git branch (optional)"))
                    .child(marked(field(&self.form.branch), &branch_problem))
                    .children(branch_problem.map(|m| field_problem_note(m, reveal)))
                    .child(text(FORK_BRANCH_HINT, 11.5, 0x7e7e7e))
                    .when(chosen, |c| {
                        c.child(row().child(subtle_action(
                            "use-suggested-directory",
                            LucideIcon::RotateCcw,
                            "Use suggested directory",
                            false,
                            cx,
                            |s, _, cx| {
                                let suggested = s.form.fork_directory.clone();
                                s.form.set_directory_silent(&suggested, cx);
                                cx.notify();
                            },
                        )))
                    }),
            );
        }
        let opts_state = self.form_options_state();
        let provider_problem = self.form.field_problem("provider", cx);
        let provider_warning = self.incompatible_provider_warning();
        let chosen_provider = items(&self.form.options["providers"])
            .iter()
            .find(|p| strval(p, "id") == self.form.provider);
        let session_model = self.form.model.read(cx).value().to_string();
        let provider_model = chosen_provider
            .map(|p| strval(p, "model"))
            .filter(|m| !m.is_empty());
        let model_warning = if provider_warning.is_none()
            && !self.form.tool.is_empty()
            && let Some(prov) = chosen_provider
        {
            super::providers::provider_model_warning(
                provider_model.as_deref(),
                &strval(prov, "api"),
                &self.form.tool,
                tool_name,
                Some(session_model.as_str()),
            )
        } else {
            None
        };
        let tool_protocol_hint = (!self.form.tool.is_empty())
            .then(|| super::providers::tool_provider_hint(&self.form.tool, tool_name));
        let (provider_hint, provider_hint_color) = if let Some(warning) = provider_warning {
            (warning, 0xe3b341)
        } else if let Some(warning) = model_warning {
            (warning, 0xe3b341)
        } else {
            match opts_state {
                OptionsState::NoMachine => (
                    "Select a machine to see its 3rd-party providers.".to_owned(),
                    0x7e7e7e,
                ),
                OptionsState::Loading => (
                    "Loading 3rd-party providers from this machine…".to_owned(),
                    0x8a8a8a,
                ),
                OptionsState::Failed => (
                    "Could not load providers from this machine. Retry or recheck the machine."
                        .to_owned(),
                    0xe3b341,
                ),
                OptionsState::Loaded if items(&self.form.options["providers"]).is_empty() => (
                    match tool_protocol_hint {
                        Some(h) => format!(
                            "{h} No 3rd-party providers configured on this machine yet. Use Manage providers to add one."
                        ),
                        None => "No 3rd-party providers configured on this machine yet. Use Manage providers to add one.".to_owned(),
                    },
                    0x7e7e7e,
                ),
                OptionsState::Loaded if self.form.provider.is_empty() => (
                    match tool_protocol_hint {
                        Some(h) => format!("{h} Currently using {tool_name}’s default provider."),
                        None => {
                            format!("{tool_name} uses its own default provider and credentials.")
                        }
                    },
                    0x7e7e7e,
                ),
                OptionsState::Loaded => {
                    if let Some(model) = super::providers::effective_provider_model(
                        provider_model.as_deref(),
                        Some(session_model.as_str()),
                    ) {
                        let source = if !session_model.trim().is_empty() {
                            "session"
                        } else {
                            "default"
                        };
                        let kimi_note = if self.form.tool == "kimi"
                            && editing.is_some()
                            && !self.form.conversation.read(cx).value().trim().is_empty()
                        {
                            " Existing Kimi conversations keep their previous model until you start a new conversation or switch via /model."
                        } else {
                            ""
                        };
                        (
                            format!(
                                "{tool_name} uses this 3rd-party provider with {source} model {model}.{kimi_note}"
                            ),
                            0x7e7e7e,
                        )
                    } else {
                        (
                            format!(
                                "{tool_name} uses this 3rd-party provider (no default model set; {tool_name} uses its own default unless Model is set above)."
                            ),
                            0x7e7e7e,
                        )
                    }
                }
            }
        };
        let mut provider_label = row().w_full().justify_between().child(field_label("Provider"));
        if opts_state == OptionsState::Failed && !self.form.target.is_empty() {
            provider_label = provider_label.child(subtle_action(
                "retry-providers-options",
                LucideIcon::RefreshCw,
                "Retry",
                false,
                cx,
                |s, _, cx| s.recheck_target_options(cx),
            ));
        } else if opts_state == OptionsState::Loaded && !self.form.target.is_empty() {
            provider_label = provider_label.child(subtle_action(
                "manage-providers",
                LucideIcon::SlidersHorizontal,
                "Manage providers",
                false,
                cx,
                |s, w, cx| s.open_providers(w, cx),
            ));
        }
        let provider_hint_el: AnyElement = if opts_state == OptionsState::Loading {
            row()
                .gap(px(6.))
                .child(
                    lucide_icon(LucideIcon::LoaderCircle)
                        .size(px(12.))
                        .text_color(rgb(0x8a8a8a))
                        .spin(),
                )
                .child(text(provider_hint, 11.5, provider_hint_color))
                .into_any_element()
        } else {
            text(provider_hint, 11.5, provider_hint_color).into_any_element()
        };
        details_card = details_card.child(card_divider()).child(
            col()
                .gap(px(7.))
                .p(px(16.))
                .child(provider_label)
                .child(marked(styled_select(&self.form.provider_select), &provider_problem))
                .children(provider_problem.map(|m| field_problem_note(m, &self.form.reveal)))
                .child(provider_hint_el),
        );
        let proxy_problem = self.form.field_problem("proxy", cx);
        let (proxy_hint, proxy_hint_color) = match opts_state {
            OptionsState::NoMachine => ("Select a machine to see its proxies.".to_owned(), 0x7e7e7e),
            OptionsState::Loading => ("Loading proxies from this machine…".to_owned(), 0x8a8a8a),
            OptionsState::Failed => (
                "Could not load proxies from this machine. Retry or recheck the machine."
                    .to_owned(),
                0xe3b341,
            ),
            OptionsState::Loaded if items(&self.form.options["proxies"]).is_empty() => (
                "No proxies configured on this machine yet. Use Manage proxies to add one."
                    .to_owned(),
                0x7e7e7e,
            ),
            OptionsState::Loaded if self.form.proxy.is_empty() => {
                (format!("{tool_name} connects to the network directly."), 0x7e7e7e)
            }
            OptionsState::Loaded => {
                (format!("{tool_name} reaches the network through this proxy."), 0x7e7e7e)
            }
        };
        let mut proxy_label = row().w_full().justify_between().child(field_label("Proxy"));
        if opts_state == OptionsState::Failed && !self.form.target.is_empty() {
            proxy_label = proxy_label.child(subtle_action(
                "retry-proxies-options",
                LucideIcon::RefreshCw,
                "Retry",
                false,
                cx,
                |s, _, cx| s.recheck_target_options(cx),
            ));
        } else if opts_state == OptionsState::Loaded && !self.form.target.is_empty() {
            proxy_label = proxy_label.child(subtle_action(
                "manage-proxies",
                LucideIcon::SlidersHorizontal,
                "Manage proxies",
                false,
                cx,
                |s, w, cx| s.open_proxies(w, cx),
            ));
        }
        let proxy_hint_el: AnyElement = if opts_state == OptionsState::Loading {
            row()
                .gap(px(6.))
                .child(
                    lucide_icon(LucideIcon::LoaderCircle)
                        .size(px(12.))
                        .text_color(rgb(0x8a8a8a))
                        .spin(),
                )
                .child(text(proxy_hint, 11.5, proxy_hint_color))
                .into_any_element()
        } else {
            text(proxy_hint, 11.5, proxy_hint_color).into_any_element()
        };
        details_card = details_card.child(card_divider()).child(
            col()
                .gap(px(7.))
                .p(px(16.))
                .child(proxy_label)
                .child(marked(styled_select(&self.form.proxy_select), &proxy_problem))
                .children(proxy_problem.map(|m| field_problem_note(m, &self.form.reveal)))
                .child(proxy_hint_el),
        );
        if !creating {
            let conversation_problem = self.form.field_problem("conversation", cx);
            let conversation = self.form.conversation.read(cx).value().to_owned();
            let mut actions = row().gap(px(6.));
            let remembered = self.form.remembered();
            if !remembered.is_empty() {
                actions = actions.child(self.remembered_menu(&remembered, conversation.trim(), cx));
            }
            if !conversation.trim().is_empty() {
                actions = actions.child(subtle_action(
                    "start-fresh",
                    LucideIcon::X,
                    "Start fresh",
                    false,
                    cx,
                    |s, _, cx| s.choose_conversation("", cx),
                ));
            }
            let mut preview = col()
                .gap(px(4.))
                .p(px(10.))
                .rounded(px(8.))
                .bg(rgb(0x121212))
                .border_1()
                .border_color(rgb(0x262626))
                .child(text("START COMMAND", 10., 0x808080).font_weight(FontWeight::SEMIBOLD));
            if let Some((command, note)) = &self.form.start_command {
                preview = preview
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(0xd4d4d4))
                            .font_family(crate::terminal::FAMILY)
                            .child(command.clone()),
                    )
                    .child(text(note.clone(), 11.5, 0x7e7e7e));
            }
            details_card = details_card
                .child(card_divider())
                .child(
                    col()
                        .gap(px(7.))
                        .p(px(16.))
                        .child(
                            row()
                                .w_full()
                                .justify_between()
                                .child(field_label("Resume conversation ID"))
                                .child(actions),
                        )
                        .child(marked(mono_field(&self.form.conversation), &conversation_problem))
                        .children(conversation_problem.map(|m| field_problem_note(m, reveal)))
                        .child(preview),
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

        // Card 3: Collapsible Launch options (Arguments & Environment variables)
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
            let reveal = &self.form.reveal;
            let problem = |field| self.form.field_problem(field, cx);
            let (instructions_problem, model_problem, context_window_problem, reasoning_effort_problem, mode_problem) = (
                problem("instructions"),
                problem("model"),
                problem("contextWindow"),
                problem("reasoningEffort"),
                problem("mode"),
            );
            let (servers_problem, args_problem, env_problem) =
                (problem("mcpServers"), problem("args"), problem("env"));
            let mut env_section = col()
                .gap(px(8.))
                .p(px(16.))
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .child(field_label("Environment variables"))
                        .child(text(
                            format!("{} / {MAX_ENV_VARS}", self.form.env_rows.len()),
                            11.5,
                            0x7e7e7e,
                        )),
                )
                .children(env_problem.map(|m| field_problem_note(m, reveal)));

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
                        .child(marked(text_area(&self.form.instructions).w_full(), &instructions_problem))
                        .children(instructions_problem.map(|m| field_problem_note(m, reveal)))
                        .child(text(
                            format!("Added to {tool_name}’s own instructions, where it accepts them."),
                            11.5,
                            0x7e7e7e,
                        )),
                )
                .child(card_divider())
                .child(
                    col()
                        .gap(px(12.))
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
                                        .child(marked(mono_field(&self.form.model), &model_problem))
                                        .children(model_problem.map(|m| field_problem_note(m, reveal))),
                                )
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(7.))
                                        .child(field_label("Max context window"))
                                        .child(marked(
                                            mono_field(&self.form.context_window),
                                            &context_window_problem,
                                        ))
                                        .children(
                                            context_window_problem
                                                .map(|m| field_problem_note(m, reveal)),
                                        ),
                                ),
                        )
                        .child(
                            row()
                                .w_full()
                                .items_start()
                                .gap(px(12.))
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(7.))
                                        .child(field_label("Reasoning effort"))
                                        .child(marked(
                                            mono_field(&self.form.reasoning_effort),
                                            &reasoning_effort_problem,
                                        ))
                                        .children(
                                            reasoning_effort_problem
                                                .map(|m| field_problem_note(m, reveal)),
                                        ),
                                )
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(7.))
                                        .child(field_label("Agent mode in Chat"))
                                        .child(marked(mono_field(&self.form.mode), &mode_problem))
                                        .children(
                                            mode_problem.map(|m| field_problem_note(m, reveal)),
                                        ),
                                ),
                        )
                        .child(text(
                            format!("Use the model, effort, and mode names {tool_name} accepts, and a token count such as 200k, 500K, or 1M for max context window."),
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
                        .child(marked(
                            text_area(&self.form.servers)
                                .w_full()
                                .font_family(crate::terminal::FAMILY),
                            &servers_problem,
                        ))
                        .children(servers_problem.map(|m| field_problem_note(m, reveal)))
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
                        .child(field_label("Arguments"))
                        .child(marked(mono_field(&self.form.args), &args_problem))
                        .children(args_problem.map(|m| field_problem_note(m, reveal)))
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
            Some(_) if !self.form.source_open && self.incompatible_provider_warning().is_some() => {
                Some("Choose a compatible provider or Default.")
            }
            Some(_) => None,
            None if self.form.targets.is_null() => Some(if self.form.lookup_failed {
                "Could not load machines."
            } else {
                "Loading machines…"
            }),
            None if self.form.target.is_empty() => Some("Select a machine to continue."),
            None if self.form.options.is_null() => Some(if self.form.lookup_failed {
                "Could not check this machine. Choose Recheck to try again."
            } else {
                "Checking installed coding tools…"
            }),
            None if !missing.is_empty() => Some("Set up machine software first."),
            None if self.form.tool.is_empty() => {
                Some("Install a coding tool on this machine first.")
            }
            _ if !self.form.source_open && self.incompatible_provider_warning().is_some() => {
                Some("Choose a compatible provider or Default.")
            }
            None => None,
        };
        let submit_label = match (creating, self.form.busy) {
            (true, true) => "Creating…",
            (true, false) if forking => "Fork session",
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
                    .on_click(cx.listener(|s, _, w, cx| s.submit_session_form(w, cx))),
            )
            .when(creating && !forking, |r| {
                let busy = self.form.busy;
                r.child(
                    div()
                        .id("save-as-template")
                        .role(gpui::accesskit::Role::Button)
                        .focusable()
                        .tab_stop(true)
                        .focus_visible(|s| s.text_color(rgb(0xffffff)))
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.))
                        .px(px(4.))
                        .py(px(4.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if busy { 0x606060 } else { 0x93c5fd }))
                        .when(!busy, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.text_color(rgb(0xbfdbfe)).underline())
                                .on_click(cx.listener(|s, _, w, cx| s.open_save_template_modal(w, cx)))
                        })
                        .child(lucide_icon(LucideIcon::BookmarkPlus).size(px(13.)))
                        .child("Save as template"),
                )
            })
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
            })
            .when(!creating, |r| {
                let (icon, label) = if self.form.source_open {
                    (LucideIcon::ListChecks, "Edit as form")
                } else {
                    (LucideIcon::Braces, "Edit source")
                };
                r.child(div().flex_1()).child(
                    Button::new("toggle-session-source")
                        .secondary()
                        .leading_icon(icon)
                        .label(label)
                        .disabled(self.form.busy || editing.is_some_and(|e| !e.loaded))
                        .on_click(cx.listener(|s, _, _, cx| s.toggle_source(cx))),
                )
            });

        let template_card = (creating && !forking).then(|| {
            let mut label_row = row()
                .w_full()
                .justify_between()
                .child(
                    row()
                        .gap(px(6.))
                        .child(
                            lucide_icon(LucideIcon::LayoutTemplate)
                                .size(px(13.))
                                .text_color(rgb(0x9a9a9a)),
                        )
                        .child(field_label("Use a template")),
                );
            if !self.form.origin.is_empty() {
                let web_url = templates_link(&self.form.origin);
                label_row = label_row.child(
                    row()
                        .gap(px(6.))
                        .child(subtle_action(
                            "refresh-templates",
                            LucideIcon::RefreshCw,
                            "Refresh",
                            false,
                            cx,
                            |s, _, cx| s.refresh_templates(cx),
                        ))
                        .child(subtle_action(
                            "manage-templates-web",
                            LucideIcon::ExternalLink,
                            "Manage on web",
                            true,
                            cx,
                            move |_, _, cx| cx.open_url(&web_url),
                        )),
                );
            }
            card().child(
                col()
                    .gap(px(7.))
                    .p(px(16.))
                    .child(label_row)
                    .child(styled_select(&self.form.template_select))
                    .when_some(self.form.template_notice.clone(), |c, note| {
                        c.child(text(note, 11.5, 0xe3b341))
                    }),
            )
        });

        let page = col().w_full().gap(px(16.)).child(header);
        if self.form.source_open {
            // Edit source: the settings as one document, in place of the fields.
            let source = card().child(
                col()
                    .gap(px(7.))
                    .p(px(16.))
                    .child(field_label("Settings"))
                    .child(
                        text_area(&self.form.source)
                            .w_full()
                            .font_family(crate::terminal::FAMILY),
                    )
                    .child(text(
                        r#"JSON with name, tool, rootDir, conversation (or null), delivery ("auto" or "manual"), instructions, model, mode, mcpServers, args, env, proxy (or null) and provider (or null)."#,
                        11.5,
                        0x7e7e7e,
                    )),
            );
            return page.child(source).child(footer);
        }
        page.children(template_card)
            .child(target_card)
            .child(details_card)
            .child(launch_card)
            .child(footer)
    }

    pub(super) fn refresh_templates(&mut self, cx: &mut Context<Self>) {
        if self.form.origin.is_empty() || self.form.account_id.is_empty() {
            return;
        }
        self.form.templates_loaded = false;
        self.form.templates_failed = false;
        self.sync_template_select(cx);
        self.call(json!({
            "op": "templates",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
        }));
        cx.notify();
    }

    pub(super) fn sync_template_select(&mut self, cx: &mut Context<Self>) {
        let options: Vec<ComboBoxOption<String>> = self
            .form
            .templates
            .iter()
            .map(|tpl| {
                let mut desc_parts: Vec<String> = Vec::new();
                if let Some(tool) = tpl.fields.tool {
                    desc_parts.push(tool.label().to_owned());
                }
                if !tpl.variables.is_empty() {
                    let count = tpl.variables.len();
                    desc_parts.push(if count == 1 {
                        format!("1 variable ({})", tpl.variables[0])
                    } else {
                        format!("{count} variables ({})", tpl.variables.join(", "))
                    });
                } else {
                    desc_parts.push("Static".to_owned());
                }
                if !tpl.description.is_empty() {
                    desc_parts.push(tpl.description.clone());
                }
                let mut opt = ComboBoxOption::new(tpl.id.clone(), tpl.name.clone())
                    .icon(LucideIcon::LayoutTemplate)
                    .description(desc_parts.join(" · "));
                let mut keywords: Vec<String> = Vec::new();
                if !tpl.description.is_empty() {
                    keywords.push(tpl.description.clone());
                }
                if let Some(tool) = tpl.fields.tool {
                    keywords.push(tool.as_str().to_owned());
                }
                for v in &tpl.variables {
                    keywords.push(v.clone());
                }
                if !keywords.is_empty() {
                    opt = opt.keywords(keywords);
                }
                opt
            })
            .collect();
        let placeholder = if !self.form.templates_loaded && !self.form.templates_failed {
            "Loading templates…".to_owned()
        } else if self.form.templates_failed {
            "Could not load templates".to_owned()
        } else if options.is_empty() {
            "No saved templates yet".to_owned()
        } else if let Some(applied) = &self.form.applied_template_name {
            format!("Applied: {applied} · choose another…")
        } else {
            "Search or choose a template…".to_owned()
        };
        let disabled = options.is_empty();
        self.form.template_select.update(cx, |cb, cx| {
            cb.set_options(options, cx);
            cb.set_values_silent(None, cx);
            cb.set_placeholder(placeholder, cx);
            cb.set_disabled(disabled, cx);
        });
    }

    pub(super) fn handle_templates(&mut self, e: &Value, cx: &mut Context<Self>) {
        if self.form.origin != e["origin"] || self.form.account_id != e["accountId"] {
            return;
        }
        self.form.templates =
            serde_json::from_value(e["templates"].clone()).unwrap_or_default();
        self.form.templates_loaded = true;
        self.form.templates_failed = false;
        self.sync_template_select(cx);
        cx.notify();
    }

    pub(super) fn handle_templates_error(&mut self, e: &Value, cx: &mut Context<Self>) {
        if self.form.origin != e["origin"] || self.form.account_id != e["accountId"] {
            return;
        }
        self.form.templates_loaded = false;
        self.form.templates_failed = true;
        self.sync_template_select(cx);
        cx.notify();
    }

    pub(super) fn handle_template_saved(&mut self, e: &Value, cx: &mut Context<Self>) {
        if self.form.origin != e["origin"] || self.form.account_id != e["accountId"] {
            return;
        }
        let Ok(saved) = serde_json::from_value::<SessionTemplate>(e["template"].clone()) else {
            return;
        };
        let saved_name = saved.name.clone();
        self.form.templates.retain(|t| t.id != saved.id);
        self.form.templates.insert(0, saved);
        self.form.templates_loaded = true;
        self.form.templates_failed = false;
        self.form.template_modal = None;
        self.sync_template_select(cx);
        self.show_toast(None, format!("Saved template \"{saved_name}\""), false, cx);
        cx.notify();
    }

    pub(super) fn handle_template_save_error(&mut self, e: &Value, cx: &mut Context<Self>) {
        if self.form.origin != e["origin"] || self.form.account_id != e["accountId"] {
            return;
        }
        let msg = strval(e, "message");
        if let Some(TemplateModal::SaveTemplate { busy, error, .. }) =
            self.form.template_modal.as_mut()
        {
            *busy = false;
            *error = Some(if msg.is_empty() {
                "Could not save template.".to_owned()
            } else {
                msg
            });
        }
        cx.notify();
    }

    pub(super) fn pick_template(&mut self, id: String, w: &mut Window, cx: &mut Context<Self>) {
        self.form
            .template_select
            .update(cx, |cb, cx| cb.set_values_silent(None, cx));
        let Some(template) = self.form.templates.iter().find(|t| t.id == id).cloned() else {
            return;
        };
        self.form.close_all(cx);
        if !template.variables.is_empty() {
            let mut inputs = Vec::with_capacity(template.variables.len());
            let mut subs = Vec::with_capacity(template.variables.len());
            for var in &template.variables {
                let placeholder = format!("Value for {var}");
                let input = cx.new(|cx| InputState::new(cx).placeholder(placeholder));
                let sub = cx.subscribe_in(
                    &input,
                    w,
                    |s: &mut Workspace, _, event: &InputEvent, w, cx| {
                        if matches!(event, InputEvent::Submit(_)) {
                            s.apply_fill_variables_modal(w, cx);
                        } else if matches!(event, InputEvent::Change(_)) {
                            cx.notify();
                        }
                    },
                );
                inputs.push((var.clone(), input));
                subs.push(sub);
            }
            if let Some((_, first)) = inputs.first() {
                first.read(cx).focus_handle(cx).focus(w, cx);
            }
            self.form.template_modal = Some(TemplateModal::FillVariables {
                template,
                inputs,
                _subscriptions: subs,
            });
            cx.notify();
        } else {
            let name = template.name.clone();
            self.apply_rendered_template(name, template.fields, cx);
        }
    }

    pub(super) fn apply_fill_variables_modal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(TemplateModal::FillVariables { template, inputs, .. }) =
            self.form.template_modal.take()
        else {
            return;
        };
        let mut values = BTreeMap::new();
        for (var, input) in &inputs {
            values.insert(var.clone(), input.read(cx).value().to_owned());
        }
        let rendered = render_template_fields(&template.fields, &values);
        self.apply_rendered_template(template.name, rendered, cx);
        self.form.name.read(cx).focus_handle(cx).focus(w, cx);
    }

    pub(super) fn apply_rendered_template(
        &mut self,
        template_name: String,
        rendered: SessionTemplateFields,
        cx: &mut Context<Self>,
    ) {
        self.form.field_error = None;
        self.form.template_notice = None;
        self.form.pending_template_tool = None;
        self.form.pending_template_proxy = None;
        self.form.pending_template_provider = None;

        // Fill form text fields.
        self.form
            .name
            .update(cx, |i, cx| i.set_value_silent(rendered.session_name.clone(), cx));
        self.form
            .directory
            .update(cx, |d, cx| d.set_value_silent(rendered.root_dir.clone(), cx));
        self.form
            .instructions
            .update(cx, |t, cx| t.set_value_silent(rendered.instructions.clone(), cx));
        self.form
            .model
            .update(cx, |i, cx| i.set_value_silent(rendered.model.clone(), cx));
        self.form
            .context_window
            .update(cx, |i, cx| i.set_value_silent(rendered.context_window.clone(), cx));
        self.form
            .reasoning_effort
            .update(cx, |i, cx| i.set_value_silent(rendered.reasoning_effort.clone(), cx));
        self.form
            .mode
            .update(cx, |i, cx| i.set_value_silent(rendered.mode.clone(), cx));
        self.form
            .servers
            .update(cx, |t, cx| t.set_value_silent(rendered.mcp_servers.clone(), cx));
        self.form
            .args
            .update(cx, |i, cx| i.set_value_silent(rendered.args.clone(), cx));
        self.form.env_rows.clear();
        for row in &rendered.env {
            self.form.push_env(&row.name, &row.value, cx);
        }

        let desired_tool = rendered.tool.map(|t| t.as_str().to_owned());
        let desired_proxy = rendered.proxy.unwrap_or_default();
        let desired_provider = rendered.provider.unwrap_or_default();

        // Switch machine if the template pins a target that exists on this account.
        let switching_target = rendered.target_id.as_deref().is_some_and(|tid| {
            !tid.is_empty()
                && tid != self.form.target
                && items(&self.form.targets)
                    .iter()
                    .any(|t| t["id"].as_str() == Some(tid))
        });

        if switching_target {
            let tid = rendered.target_id.unwrap();
            self.form.pending_template_tool = desired_tool;
            self.form.pending_template_proxy = (!desired_proxy.is_empty()).then_some(desired_proxy);
            self.form.pending_template_provider =
                (!desired_provider.is_empty()).then_some(desired_provider);
            self.form.proxy.clear();
            self.form.provider.clear();
            self.select_target(tid, cx);
        } else if self.form.options.is_object() {
            self.reconcile_template_machine_choices(desired_tool, desired_proxy, desired_provider);
            self.sync_tool_select(cx);
        } else {
            self.form.pending_template_tool = desired_tool;
            self.form.pending_template_proxy = (!desired_proxy.is_empty()).then_some(desired_proxy);
            self.form.pending_template_provider =
                (!desired_provider.is_empty()).then_some(desired_provider);
            self.form.proxy.clear();
            self.form.provider.clear();
            self.sync_tool_select(cx);
        }

        self.form.launch_open = self.form.configured_launch_summary(cx).is_some();
        self.form.applied_template_name = Some(template_name);
        self.sync_template_select(cx);
        cx.notify();
    }

    pub(super) fn reconcile_template_machine_choices(
        &mut self,
        desired_tool: Option<String>,
        desired_proxy: String,
        desired_provider: String,
    ) {
        let mut notices = Vec::new();
        let tools: Vec<&str> = items(&self.form.options["tools"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if let Some(tool) = desired_tool {
            if tools.contains(&tool.as_str()) {
                self.form.tool = tool;
            } else {
                notices.push(format!(
                    "Template prefers {}, which is not installed on this machine.",
                    harness_label(&tool)
                ));
            }
        }
        if desired_proxy.is_empty() {
            self.form.proxy.clear();
        } else if items(&self.form.options["proxies"])
            .iter()
            .any(|p| strval(p, "id") == desired_proxy)
        {
            self.form.proxy = desired_proxy;
        } else {
            self.form.proxy.clear();
            notices.push("Template proxy is not configured on this machine; using No proxy.".into());
        }
        if desired_provider.is_empty() {
            self.form.provider.clear();
        } else if items(&self.form.options["providers"])
            .iter()
            .any(|p| strval(p, "id") == desired_provider)
        {
            self.form.provider = desired_provider;
        } else {
            self.form.provider.clear();
            notices.push("Template provider is not configured on this machine; using Default.".into());
        }
        self.form.template_notice = (!notices.is_empty()).then(|| notices.join(" "));
    }

    pub(super) fn open_save_template_modal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.form.busy || self.form.editing.is_some() || self.form.forking.is_some() {
            return;
        }
        self.form.close_all(cx);
        let fields = self.form.snapshot_template_fields(cx);
        let variables = extract_template_variables(&fields);
        let initial_name = if !fields.session_name.is_empty()
            && !fields.session_name.contains("{{")
            && fields.session_name.chars().count() <= 80
        {
            fields.session_name.clone()
        } else {
            String::new()
        };
        let name = cx.new(|cx| {
            let mut state = InputState::new(cx)
                .placeholder("e.g. Feature branch workflow")
                .max_length(80);
            if !initial_name.is_empty() {
                state.set_value_silent(initial_name, cx);
            }
            state
        });
        let description = cx.new(|cx| {
            InputState::new(cx)
                .placeholder("Optional short note shown when choosing a template")
                .max_length(280)
        });
        let sub_name = cx.subscribe(&name, |s: &mut Workspace, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Submit(_)) {
                s.submit_save_template_modal(cx);
            } else if matches!(event, InputEvent::Change(_))
                && let Some(TemplateModal::SaveTemplate { error, .. }) =
                    s.form.template_modal.as_mut()
            {
                *error = None;
                cx.notify();
            }
        });
        let sub_desc = cx.subscribe(&description, |s: &mut Workspace, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Submit(_)) {
                s.submit_save_template_modal(cx);
            }
        });
        name.read(cx).focus_handle(cx).focus(w, cx);
        self.form.template_modal = Some(TemplateModal::SaveTemplate {
            name,
            description,
            fields,
            variables,
            busy: false,
            error: None,
            _subscriptions: vec![sub_name, sub_desc],
        });
        cx.notify();
    }

    pub(super) fn submit_save_template_modal(&mut self, cx: &mut Context<Self>) {
        let Some(TemplateModal::SaveTemplate {
            name,
            description,
            fields,
            busy,
            error,
            ..
        }) = self.form.template_modal.as_mut()
        else {
            return;
        };
        if *busy {
            return;
        }
        let input = SessionTemplateInput {
            name: name.read(cx).value().trim().to_owned(),
            description: description.read(cx).value().trim().to_owned(),
            fields: fields.clone(),
        };
        if let Err(err) = input.validate() {
            *error = Some(err.message);
            cx.notify();
            return;
        }
        *busy = true;
        *error = None;
        let payload = json!({
            "op": "saveTemplate",
            "origin": self.form.origin,
            "accountId": self.form.account_id,
            "input": input,
        });
        self.call(payload);
        cx.notify();
    }

    pub(super) fn close_template_modal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.form.template_modal.take().is_some() {
            self.form.name.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        }
    }

    pub(super) fn confirm_template_modal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match &self.form.template_modal {
            Some(TemplateModal::FillVariables { .. }) => self.apply_fill_variables_modal(w, cx),
            Some(TemplateModal::SaveTemplate { .. }) => self.submit_save_template_modal(cx),
            None => {}
        }
    }

    pub(super) fn template_modal_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.page != Page::SessionForm {
            return None;
        }
        let modal = self.form.template_modal.as_ref()?;
        let dialog_card: Div = match modal {
            TemplateModal::FillVariables { template, inputs, .. } => {
                let mut values = BTreeMap::new();
                for (var, input) in inputs {
                    values.insert(var.clone(), input.read(cx).value().to_owned());
                }
                let rendered = render_template_fields(&template.fields, &values);
                let mut preview_rows: Vec<(&'static str, String)> = Vec::new();
                let mut push_preview = |label: &'static str, raw: &str, out: &str| {
                    if raw.contains("{{") || raw.contains("{%") {
                        preview_rows.push((label, out.to_owned()));
                    }
                };
                push_preview("Name", &template.fields.session_name, &rendered.session_name);
                push_preview("Directory", &template.fields.root_dir, &rendered.root_dir);
                push_preview("Instructions", &template.fields.instructions, &rendered.instructions);
                push_preview("Model", &template.fields.model, &rendered.model);
                push_preview("Context", &template.fields.context_window, &rendered.context_window);
                push_preview("Effort", &template.fields.reasoning_effort, &rendered.reasoning_effort);
                push_preview("Mode", &template.fields.mode, &rendered.mode);
                push_preview("MCP servers", &template.fields.mcp_servers, &rendered.mcp_servers);
                push_preview("Arguments", &template.fields.args, &rendered.args);
                for (raw_env, out_env) in template.fields.env.iter().zip(rendered.env.iter()) {
                    if raw_env.name.contains("{{") || raw_env.value.contains("{{") {
                        preview_rows.push(("Env", format!("{}={}", out_env.name, out_env.value)));
                    }
                }

                let subtitle = if !template.description.is_empty() {
                    template.description.clone()
                } else {
                    format!(
                        "Fill in {} for this template.",
                        if template.variables.len() == 1 {
                            "the variable".to_owned()
                        } else {
                            format!("the {} variables", template.variables.len())
                        }
                    )
                };

                let mut fields_col = col().gap(px(12.));
                for (var, input) in inputs {
                    fields_col = fields_col.child(
                        col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_family(crate::terminal::FAMILY)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xd4d4d4))
                                    .child(format!("{{{{ {var} }}}}")),
                            )
                            .child(field(input)),
                    );
                }

                let preview_box = (!preview_rows.is_empty()).then(|| {
                    let mut list = col()
                        .gap(px(6.))
                        .p(px(10.))
                        .rounded(px(8.))
                        .bg(rgb(0x101010))
                        .border_1()
                        .border_color(rgb(0x262626))
                        .child(
                            text("PREVIEW", 10., 0x808080).font_weight(FontWeight::SEMIBOLD),
                        );
                    for (label, value) in preview_rows {
                        list = list.child(
                            row()
                                .w_full()
                                .items_start()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .w(px(90.))
                                        .flex_none()
                                        .text_size(px(11.5))
                                        .text_color(rgb(0x8a8a8a))
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .font_family(crate::terminal::FAMILY)
                                        .text_color(rgb(if value.is_empty() {
                                            0x666666
                                        } else {
                                            0xe5e5e5
                                        }))
                                        .child(if value.is_empty() {
                                            "(empty)".to_owned()
                                        } else {
                                            value
                                        }),
                                ),
                        );
                    }
                    list
                });

                col()
                    .w(px(520.))
                    .max_h(px(620.))
                    .rounded(px(12.))
                    .bg(rgb(0x141414))
                    .border_1()
                    .border_color(rgb(0x2e2e2e))
                    .shadow_lg()
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .items_start()
                            .px(px(18.))
                            .pt(px(16.))
                            .pb(px(12.))
                            .border_b_1()
                            .border_color(rgb(0x222222))
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(3.))
                                    .child(
                                        text(format!("Use \"{}\"", template.name), 15., 0xfafafa)
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(text(subtitle, 12., 0x888888)),
                            )
                            .child(icon(
                                "close-template-vars-modal",
                                LucideIcon::X,
                                cx,
                                |s, w, cx| s.close_template_modal(w, cx),
                            )),
                    )
                    .child(
                        div()
                            .id("template-vars-body")
                            .flex_1()
                            .overflow_y_scroll()
                            .p(px(18.))
                            .child(col().gap(px(14.)).child(fields_col).children(preview_box)),
                    )
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .gap(px(8.))
                            .px(px(18.))
                            .py(px(12.))
                            .border_t_1()
                            .border_color(rgb(0x222222))
                            .child(
                                Button::new("cancel-template-vars")
                                    .secondary()
                                    .label("Cancel")
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.close_template_modal(w, cx)
                                    })),
                            )
                            .child(
                                Button::new("apply-template-vars")
                                    .primary()
                                    .label("Apply template")
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.apply_fill_variables_modal(w, cx)
                                    })),
                            ),
                    )
            }
            TemplateModal::SaveTemplate {
                name,
                description,
                variables,
                busy,
                error,
                ..
            } => {
                let busy = *busy;
                let has_name = !name.read(cx).value().trim().is_empty();
                let mut vars_box = col()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(rgb(0x101010))
                    .border_1()
                    .border_color(rgb(0x262626));
                if !variables.is_empty() {
                    let mut chips = div().flex().flex_row().flex_wrap().gap(px(6.));
                    for var in variables {
                        chips = chips.child(
                            div()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(5.))
                                .bg(rgb(0x1f2937))
                                .border_1()
                                .border_color(rgb(0x334155))
                                .font_family(crate::terminal::FAMILY)
                                .text_size(px(11.5))
                                .text_color(rgb(0x93c5fd))
                                .child(format!("{{{{ {var} }}}}")),
                        );
                    }
                    vars_box = vars_box
                        .child(
                            text(
                                format!("Detected variables ({})", variables.len()),
                                12.,
                                0xd4d4d4,
                            )
                            .font_weight(FontWeight::MEDIUM),
                        )
                        .child(chips)
                        .child(text(
                            "Outpost will prompt for these values when this template is applied.",
                            11.5,
                            0x808080,
                        ));
                } else {
                    vars_box = vars_box.child(text(
                        "Static template (no variables detected). You can optionally add {{ name | kebabCase }} placeholders in any field, or edit templates on the web.",
                        11.5,
                        0x888888,
                    ));
                }

                col()
                    .w(px(460.))
                    .rounded(px(12.))
                    .bg(rgb(0x141414))
                    .border_1()
                    .border_color(rgb(0x2e2e2e))
                    .shadow_lg()
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .items_start()
                            .px(px(18.))
                            .pt(px(16.))
                            .pb(px(12.))
                            .border_b_1()
                            .border_color(rgb(0x222222))
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(3.))
                                    .child(
                                        text("Save as template", 15., 0xfafafa)
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(text(
                                        "Reuse these session settings on the web and in Outpost Desktop.",
                                        12.,
                                        0x888888,
                                    )),
                            )
                            .child(icon(
                                "close-save-template-modal",
                                LucideIcon::X,
                                cx,
                                |s, w, cx| s.close_template_modal(w, cx),
                            )),
                    )
                    .child(
                        col()
                            .gap(px(12.))
                            .p(px(18.))
                            .child(
                                col()
                                    .gap(px(5.))
                                    .child(field_label("Template name"))
                                    .child(field(name)),
                            )
                            .child(
                                col()
                                    .gap(px(5.))
                                    .child(field_label("Description (optional)"))
                                    .child(field(description)),
                            )
                            .child(vars_box)
                            .when_some(error.clone(), |c, msg| {
                                c.child(
                                    row()
                                        .gap(px(6.))
                                        .p(px(8.))
                                        .rounded(px(7.))
                                        .bg(rgb(0x2a1414))
                                        .border_1()
                                        .border_color(rgb(0x5c2626))
                                        .child(
                                            lucide_icon(LucideIcon::CircleExclamationPoint)
                                                .size(px(13.))
                                                .text_color(rgb(0xf87171)),
                                        )
                                        .child(text(msg, 12., 0xfecaca).flex_1().min_w_0()),
                                )
                            }),
                    )
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .gap(px(8.))
                            .px(px(18.))
                            .py(px(12.))
                            .border_t_1()
                            .border_color(rgb(0x222222))
                            .child(
                                Button::new("cancel-save-template")
                                    .secondary()
                                    .label("Cancel")
                                    .disabled(busy)
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.close_template_modal(w, cx)
                                    })),
                            )
                            .child(
                                Button::new("confirm-save-template")
                                    .primary()
                                    .label(if busy { "Saving…" } else { "Save template" })
                                    .disabled(busy || !has_name)
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.submit_save_template_modal(cx)
                                    })),
                            ),
                    )
            }
        };

        Some(
            div()
                .id("template-modal-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x000000b8))
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .child(dialog_card)
                .into_any_element(),
        )
    }

    /// The conversations this session has had with the form's tool, to resume one.
    fn remembered_menu(&self, remembered: &[String], current: &str, cx: &Context<Self>) -> AnyElement {
        let open = self.overlay == Some(OverlayMenu::Remembered);
        let entries = remembered
            .iter()
            .map(|id| {
                let chosen = id.clone();
                MenuEntry::checkbox_item(
                    id.clone(),
                    id == current,
                    cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.overlay = None;
                        s.choose_conversation(&chosen, cx);
                    }),
                )
            })
            .collect::<Vec<_>>();
        let trigger = div()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, _: &MouseDownEvent, _, cx| {
                    s.overlay = (!open).then_some(OverlayMenu::Remembered);
                    cx.notify();
                }),
            )
            .child(
                row()
                    .id("remembered-conversations")
                    .gap(px(5.))
                    .px(px(9.))
                    .py(px(4.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgb(0x2e2e2e))
                    .bg(rgb(if open { 0x222222 } else { 0x161616 }))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xd4d4d4))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x222222)))
                    .child(lucide_icon(LucideIcon::RotateCcwClock).size(px(12.)))
                    .child("Remembered")
                    .child(lucide_icon(LucideIcon::ChevronDown).size(px(11.))),
            );
        dropdown_menu("remembered-conversations-menu", open)
            .trigger(trigger)
            .min_width(px(260.))
            .max_width(px(420.))
            .max_height(px(320.))
            .on_close(cx.listener(|s, _, _, cx| {
                if s.overlay == Some(OverlayMenu::Remembered) {
                    s.overlay = None;
                    cx.notify();
                }
            }))
            .entries(entries)
            .into_any_element()
    }
}

#[cfg(test)]
mod fork_tests {
    use super::{OptionsState, fork_name, options_state, worktree_path};
    use serde_json::{Value, json};

    // The same cases as tests/unit/fork-settings.test.ts, so both apps suggest alike.
    #[test]
    fn a_fork_is_named_after_its_source_numbered_past_names_the_machine_has() {
        assert_eq!(fork_name("Billing", &[]), "Billing (fork)");
        assert_eq!(fork_name("Billing", &["billing (FORK)".into()]), "Billing (fork 2)");
        assert_eq!(
            fork_name("Billing", &["Billing (fork)".into(), "Billing (fork 2)".into()]),
            "Billing (fork 3)"
        );
        let long = fork_name(&"x".repeat(80), &[]);
        assert_eq!(long.chars().count(), 80);
        assert!(long.ends_with("x (fork)"));
    }

    #[test]
    fn a_worktree_sits_beside_the_source_directory_named_after_the_branch() {
        assert_eq!(worktree_path("~/app", "feature/NewLogin_API"), "~/app-feature-new-login-api");
        assert_eq!(worktree_path("~/app/", "fix/HTTPError"), "~/app-fix-http-error");
        assert_eq!(worktree_path("/", "main"), "/-main");
        assert_eq!(worktree_path("~/app", "  "), "");
        assert_eq!(worktree_path("~/app", "Ünïcode/Zweig"), "~/app-ünïcode-zweig");
    }

    #[test]
    fn options_state_distinguishes_no_machine_loading_failed_and_loaded() {
        assert_eq!(options_state("", &Value::Null, false, false), OptionsState::NoMachine);
        assert_eq!(options_state("", &Value::Null, false, true), OptionsState::Loading);
        assert_eq!(options_state("m1", &Value::Null, false, false), OptionsState::Loading);
        assert_eq!(options_state("m1", &Value::Null, true, false), OptionsState::Failed);
        assert_eq!(
            options_state("m1", &json!({ "proxies": [], "providers": [] }), false, false),
            OptionsState::Loaded
        );
    }
}

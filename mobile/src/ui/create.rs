//! New, edit and fork use one form. A mutation freezes its inputs until the
//! server answers. Retrying an unchanged creation reuses its request id.
use super::{controls::*, *};
use outpost_client::{
    ServiceError,
    auth::random_uuid,
    catalogue::Target,
    creation::{self, Options},
    error::Result,
    session::{self, Details},
};
use outpost_protocol::{
    harness::{HarnessId, preview_start_command},
    session::{
        DeliveryMode, ForkInput, LaunchSettings, SessionInput, SessionSettings,
        format_context_window, parse_opt_context_window, parse_opt_reasoning_effort,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    New,
    Edit,
    Fork,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Machine,
    Provider,
    Proxy,
}

pub(super) struct Form {
    mode: Mode,
    machine: Target,
    source: Option<Details>,
    json: Option<Field<TextBoxState>>,
    options: Option<Options>,
    name: Field<InputState>,
    folder: Field<InputState>,
    branch: Field<InputState>,
    suggested: String,
    directories: Option<session::Suggestions>,
    create_directory: bool,
    selected: Option<HarnessId>,
    launch: Launch,
    advanced: bool,
    picker: Option<picker::Choices>,
    pending: Option<(String, SessionInput, String)>,
    saving: bool,
}

/// Less frequent launch settings stay collapsed. JSON fields use the exact
/// typed maps in the protocol, so saving a rename preserves every option.
struct Launch {
    instructions: Field<TextBoxState>,
    model: Field<InputState>,
    context_window: Field<InputState>,
    reasoning_effort: Field<InputState>,
    mode: Field<InputState>,
    args: Field<InputState>,
    env: Field<TextBoxState>,
    servers: Field<TextBoxState>,
    proxy: Option<String>,
    provider: Option<String>,
    conversation: Field<InputState>,
    delivery: DeliveryMode,
}
fn optional(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}
impl Launch {
    fn new(baseline: Option<&SessionSettings>, edit: bool, cx: &mut Context<Phone>) -> Self {
        let v = baseline.map(|s| s.launch.clone()).unwrap_or_default();
        let conversation = baseline
            .filter(|_| edit)
            .and_then(|s| s.conversation.as_deref())
            .unwrap_or_default();
        let args = field("Extra arguments", &v.args, 65536, cx);
        cx.observe(&args, |_, _, cx| cx.notify()).detach();
        let launch = Self {
            instructions: multiline(
                "Instructions",
                v.instructions.as_deref().unwrap_or_default(),
                32000,
                4,
                cx,
            ),
            model: field(
                "Tool default",
                v.model.as_deref().unwrap_or_default(),
                1024,
                cx,
            ),
            context_window: field(
                "Tool default (e.g. 200k, 1M)",
                &v.context_window
                    .map(format_context_window)
                    .unwrap_or_default(),
                32,
                cx,
            ),
            reasoning_effort: field(
                "Tool default (e.g. low, high, max)",
                v.reasoning_effort.as_deref().unwrap_or_default(),
                64,
                cx,
            ),
            mode: field(
                "Tool default",
                v.mode.as_deref().unwrap_or_default(),
                1024,
                cx,
            ),
            args,
            env: multiline(
                "{}",
                &serde_json::to_string_pretty(&v.env).unwrap(),
                1024 * 1024,
                3,
                cx,
            ),
            servers: multiline(
                "{}",
                &serde_json::to_string_pretty(&v.mcp_servers).unwrap(),
                1024 * 1024,
                4,
                cx,
            ),
            proxy: v.proxy,
            provider: v.provider,
            conversation: field("New conversation", conversation, 4096, cx),
            delivery: baseline.map(|s| s.delivery).unwrap_or_default(),
        };
        for input in [&launch.model, &launch.context_window, &launch.reasoning_effort, &launch.conversation] {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
        }
        cx.observe(&launch.instructions, |_, _, cx| cx.notify())
            .detach();
        launch
    }

    fn settings(&self, cx: &App) -> Result<LaunchSettings> {
        let context_window = parse_opt_context_window(self.context_window.read(cx).value())?;
        let reasoning_effort = parse_opt_reasoning_effort(self.reasoning_effort.read(cx).value())?;
        Ok(LaunchSettings {
            instructions: optional(self.instructions.read(cx).value()),
            model: optional(self.model.read(cx).value()),
            context_window,
            reasoning_effort,
            mode: optional(self.mode.read(cx).value()),
            args: self.args.read(cx).value().to_owned(),
            env: serde_json::from_str(
                &optional(self.env.read(cx).value()).unwrap_or_else(|| "{}".into()),
            )
            .map_err(|e| ServiceError::new(format!("Invalid environment JSON. {e}")))?,
            mcp_servers: serde_json::from_str(
                &optional(self.servers.read(cx).value()).unwrap_or_else(|| "{}".into()),
            )
            .map_err(|e| ServiceError::new(format!("Invalid MCP JSON. {e}")))?,
            proxy: self.proxy.clone(),
            provider: self.provider.clone(),
        })
    }
}
impl Form {
    fn new(
        mode: Mode,
        machine: Target,
        source: Option<Details>,
        taken: &[String],
        cx: &mut Context<Phone>,
    ) -> Self {
        let settings = source
            .as_ref()
            .map(|d| SessionSettings::from_session(&d.session));
        let mut name = settings
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_default();
        if mode == Mode::Fork {
            name = session::fork_name(&name, taken)
        }
        let suggested = settings
            .as_ref()
            .map(|s| s.root_dir.clone())
            .unwrap_or_default();
        let branch = field("Use the same directory", "", 256, cx);
        cx.observe(&branch, |s, _, cx| {
            if let Some(form) = &mut s.creation
                && form.mode == Mode::Fork
                && let Some(src) = &form.source
            {
                let branch = form.branch.read(cx).value().trim();
                let root = &src.session.root_dir;
                let next = if branch.is_empty() {
                    root.clone()
                } else {
                    session::worktree_path(root, branch)
                };
                if form.folder.read(cx).value() == form.suggested {
                    form.folder
                        .update(cx, |f, cx| f.set_value_silent(next.clone(), cx));
                }
                form.suggested = next;
                cx.notify();
            }
        })
        .detach();
        Self {
            mode,
            machine,
            source,
            json: None,
            options: None,
            name: field("Session name", &name, 80, cx),
            folder: field("~/workspace", &suggested, 4096, cx),
            branch,
            suggested,
            directories: None,
            create_directory: false,
            selected: settings.as_ref().map(|s| s.tool),
            launch: Launch::new(settings.as_ref(), mode == Mode::Edit, cx),
            advanced: false,
            picker: None,
            pending: None,
            saving: false,
        }
    }

    fn request_id(&mut self, input: &SessionInput) -> String {
        if let Some((target, prior, id)) = &self.pending
            && *target == self.machine.id
            && prior == input
        {
            return id.clone();
        }
        let id = random_uuid();
        self.pending = Some((self.machine.id.clone(), input.clone(), id.clone()));
        id
    }

    fn settings(&self, cx: &App) -> Result<SessionSettings> {
        if let Some(source) = &self.json {
            return session::parse_session_source(source.read(cx).value());
        }
        let settings = SessionSettings {
            name: self.name.read(cx).value().trim().to_owned(),
            root_dir: self.folder.read(cx).value().trim().to_owned(),
            tool: self
                .selected
                .ok_or_else(|| ServiceError::new("Choose a coding tool."))?,
            conversation: optional(self.launch.conversation.read(cx).value()),
            delivery: self.launch.delivery,
            launch: self.launch.settings(cx)?,
        };
        settings.validate()?;
        Ok(settings)
    }
}

impl Phone {
    pub(super) fn begin_creation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let filter = self.servers.scope.as_ref().and_then(|s| s.target.as_ref());
        let Some(machine) = self
            .catalogue
            .targets
            .iter()
            .find(|m| filter.is_none_or(|target| m.id == target.id))
            .cloned()
        else {
            self.notice = Some(if filter.is_some() {
                "This machine is unavailable. Refresh Sessions or change the filter.".into()
            } else {
                "Connect a machine to this server first.".into()
            });
            cx.notify();
            return;
        };
        self.dismiss_keyboard(w, cx);
        self.creation = Some(Form::new(Mode::New, machine.clone(), None, &[], cx));
        self.page = Page::New;
        self.choose_machine(machine, cx);
    }

    fn choose_machine(&mut self, machine: Target, cx: &mut Context<Self>) {
        let (Some(account), Some(form)) = (self.account.clone(), &mut self.creation) else {
            return;
        };
        form.saving = false;
        if form.machine != machine {
            form.launch.proxy = None;
            form.launch.provider = None;
            form.selected = None;
            form.create_directory = false;
            form.directories = None;
            form.pending = None;
        }
        form.machine = machine.clone();
        form.options = None;
        self.run(
            async move { account.options(&machine).await },
            |s, options, _| {
                if let Some(form) = &mut s.creation {
                    if form.selected.is_none() {
                        form.selected = options
                            .tools
                            .first()
                            .and_then(|id| HarnessId::from_str_id(id));
                    }
                    form.options = Some(options);
                }
            },
            cx,
        );
    }

    pub(super) fn edit_session(&mut self, fork: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some((account, remote)) = self.remote_session() else {
            return;
        };
        let selected = self.selected.as_ref().unwrap();
        let machine = Target {
            id: selected.session.target_id.clone(),
            name: selected.machine.clone().unwrap_or_default(),
        };
        self.dismiss_keyboard(w, cx);
        self.page = Page::New;
        self.run(
            async move { session::details(account.request(remote.get()).await?) },
            move |s, details, cx| {
                let taken = s
                    .catalogue
                    .sessions
                    .iter()
                    .filter(|c| c.session.target_id == machine.id)
                    .map(|c| {
                        c.title
                            .strip_suffix(&format!(" · {}", machine.name))
                            .unwrap_or(&c.title)
                            .to_owned()
                    })
                    .collect::<Vec<_>>();
                let mode = if fork { Mode::Fork } else { Mode::Edit };
                s.creation = Some(Form::new(mode, machine.clone(), Some(details), &taken, cx));
                s.choose_machine(machine, cx);
            },
            cx,
        );
    }

    fn close_picker(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        if let Some(form) = &mut self.creation {
            form.picker = None;
            cx.notify();
        }
    }

    pub(super) fn cancel_creation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() && self.creation.as_ref().is_some_and(|f| f.saving) {
            return;
        }
        if self.creation.as_ref().is_some_and(|f| f.picker.is_some()) {
            self.close_picker(w, cx);
            return;
        }
        self.dismiss_keyboard(w, cx);
        self.job = None;
        self.creation = None;
        self.notice = None;
        self.page = if self.selected.is_some() {
            Page::Menu
        } else {
            Page::Sessions
        };
        cx.notify();
    }
    fn directories(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let (Some(account), Some(f)) = (self.account.clone(), &mut self.creation) else {
            return;
        };
        f.saving = false;
        let prefix = f.folder.read(cx).value().to_owned();
        let target = f.machine.id.clone();
        self.dismiss_keyboard(w, cx);
        self.run(
            async move {
                session::directories(
                    account
                        .request(session::directories_call(&target, &prefix)?)
                        .await?,
                )
            },
            |s, items, _| {
                if let Some(form) = &mut s.creation {
                    form.directories = Some(items);
                }
            },
            cx,
        )
    }

    fn toggle_source(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        let Some(form) = &mut self.creation else {
            return;
        };
        self.notice = None;
        match form.settings(cx) {
            Err(error) => self.notice = Some(error.message),
            Ok(settings) if form.json.is_none() => {
                let source =
                    serde_json::to_string_pretty(&settings).expect("session settings serialize");
                form.json = Some(multiline("Session JSON", &source, 1024 * 1024, 12, cx));
            }
            Ok(settings) => {
                form.name
                    .update(cx, |f, cx| f.set_value_silent(settings.name.clone(), cx));
                form.folder.update(cx, |f, cx| {
                    f.set_value_silent(settings.root_dir.clone(), cx)
                });
                form.selected = Some(settings.tool);
                form.launch = Launch::new(Some(&settings), true, cx);
                form.json = None;
            }
        }
        cx.notify();
    }

    fn submit_creation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        self.dismiss_keyboard(w, cx);
        if let Err(err) = self.submit_form(cx) {
            self.notice = Some(err.message);
            cx.notify();
        }
    }
    fn submit_form(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let Some(account) = self.account.clone() else {
            return Ok(());
        };
        let Some(form) = &mut self.creation else {
            return Ok(());
        };
        let settings = form.settings(cx)?;
        if form.mode == Mode::Edit {
            let src = &form.source.as_ref().unwrap().session;
            let Some(delta) =
                SessionSettings::from_session(src).diff(&settings, src.config.revision)
            else {
                self.creation = None;
                self.page = Page::Terminal;
                cx.notify();
                return Ok(());
            };
            let remote = account.remote(&self.selected.as_ref().unwrap().session)?;
            let call = remote.update(&delta)?;
            form.saving = true;
            self.run(
                async move { session::saved(account.request(call).await?) },
                |s, saved, _| {
                    if let Some(selected) = &mut s.selected {
                        selected.title = saved.name;
                        selected.tool = saved.tool;
                        selected.detail = saved.root_dir;
                    }
                    s.creation = None;
                    s.page = if saved.restart {
                        Page::Confirm(Confirm::Restart)
                    } else {
                        Page::Terminal
                    };
                },
                cx,
            );
        } else {
            let fork = form.source.as_ref().map(|d| ForkInput {
                session: d.session.id.clone(),
                branch: optional(form.branch.read(cx).value()),
            });
            let input = creation::session_input(
                settings.name,
                settings.root_dir,
                settings.tool,
                settings.launch,
                form.create_directory,
                fork,
            );
            input.validate()?;
            let id = form.request_id(&input);
            let machine = form.machine.clone();
            form.saving = true;
            self.run(
                async move { account.create(machine, input, id).await },
                |s, choice, cx| {
                    if s.selected.is_some() {
                        s.detach_terminal(cx);
                    }
                    s.creation = None;
                    s.enter_session(choice, StartPolicy::StartIfStopped, cx);
                },
                cx,
            );
        }
        Ok(())
    }
}

mod picker;
mod view;

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use crate::ui::{self, demo, servers::Scope};
    use gpui::TestAppContext;

    #[test]
    fn new_session_uses_the_filtered_machine_or_reports_it_missing() {
        outpost_client::api::install_tls();
        let mut app = TestAppContext::single();
        app.update(ui::init);
        app.add_window(demo::catalogue)
            .update(&mut app, |s, w, cx| {
                let target = s.catalogue.targets[1].clone();
                // Keep the form offline while testing its initial selection.
                let account = s.account.take().unwrap();
                s.set_scope(Some(Scope {
                    account: account.clone(),
                    target: Some(target.clone()),
                }));
                s.begin_creation(w, cx);
                assert_eq!(s.creation.as_ref().unwrap().machine, target);
                s.account = Some(account);
                s.cancel_creation(w, cx);
                s.catalogue.targets.remove(1);
                s.begin_creation(w, cx);
                assert!(s.creation.is_none());
                assert!(s.notice.is_some());
            })
            .unwrap();
    }
}

#[cfg(all(feature = "ui-tests", any(target_os = "macos", target_os = "linux")))]
pub(super) fn example(cx: &mut Context<Phone>) -> Form {
    let machine = Target {
        id: "box-0".into(),
        name: "Studio".into(),
    };
    let mut form = Form::new(Mode::New, machine, None, &[], cx);
    form.name
        .update(cx, |n, cx| n.set_value_silent("Release checks", cx));
    form.folder
        .update(cx, |f, cx| f.set_value_silent("~/dev/outpost", cx));
    let options = serde_json::json!({
        "tools": ["codex", "claude"],
        "missing": [],
        "proxies": [],
        "providers": []
    });
    form.options = Some(creation::parse_options(Some(options)).unwrap());
    form.selected = HarnessId::from_str_id("codex");
    let settings = form.settings(cx).unwrap();
    assert_eq!(settings.name, "Release checks");
    let input = creation::session_input(
        settings.name,
        settings.root_dir,
        settings.tool,
        settings.launch,
        false,
        None,
    );
    let key = form.request_id(&input);
    assert_eq!(key, form.request_id(&input));
    let mut next = input.clone();
    next.create_directory = Some(true);
    assert_ne!(key, form.request_id(&next));
    form
}

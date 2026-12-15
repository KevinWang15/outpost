use super::*;
use outpost_native_ui::agent_mark::AgentMark;
use outpost_protocol::provider::{
    ProviderApi, provider_compatibility_warning, provider_model_warning,
};

impl Picker {
    fn title(self) -> &'static str {
        match self {
            Self::Machine => "Machine",
            Self::Provider => "Provider",
            Self::Proxy => "Proxy",
        }
    }

    fn row(self, name: &str, cx: &mut Context<Phone>) -> Stateful<Div> {
        let icon = if self == Self::Proxy {
            LucideIcon::Network
        } else {
            LucideIcon::Server
        };
        row(self.title(), icon, name.to_owned())
            .child(chevron())
            .on_click(cx.listener(move |s, _, w, cx| {
                s.dismiss_keyboard(w, cx);
                if let Some(f) = &mut s.creation {
                    f.picker = Some(self);
                    cx.notify();
                }
            }))
    }
}

impl Form {
    fn profiles(&self, picker: Picker) -> (&Option<String>, Vec<(&String, &String)>) {
        let options = self.options.iter();
        if picker == Picker::Provider {
            (
                &self.launch.provider,
                options
                    .flat_map(|o| &o.providers)
                    .map(|p| (&p.id, &p.name))
                    .collect(),
            )
        } else {
            (
                &self.launch.proxy,
                options
                    .flat_map(|o| &o.proxies)
                    .map(|p| (&p.id, &p.name))
                    .collect(),
            )
        }
    }

    fn provider_warning(&self, cx: &App) -> Option<String> {
        let tool = self.selected?;
        let id = self.launch.provider.as_ref()?;
        let provider = self
            .options
            .as_ref()?
            .providers
            .iter()
            .find(|p| &p.id == id)?;
        let api = ProviderApi::ALL
            .into_iter()
            .find(|api| api.as_str() == provider.api)?;
        provider_compatibility_warning(api, tool).or_else(|| {
            provider_model_warning(
                provider.model.as_deref(),
                api,
                tool,
                optional(self.launch.model.read(cx).value()).as_deref(),
            )
        })
    }
}

impl Phone {
    pub(in crate::ui) fn new_session(&self, keyboard: bool, cx: &mut Context<Self>) -> Div {
        let busy = self.job.is_some();
        let Some(f) = &self.creation else {
            return self
                .panel("Session settings", Self::cancel_creation, cx)
                .child(div().px(px(18.)).child(hint(if busy {
                    "Loading…"
                } else {
                    "Return to session actions to try again."
                })));
        };
        let (title, button) = match f.mode {
            Mode::New => ("New session", "Create and start"),
            Mode::Edit => ("Edit session", "Save changes"),
            Mode::Fork => ("Fork session", "Fork and start"),
        };
        let view = self.panel(title, Self::cancel_creation, cx);
        if f.saving && busy {
            return view.child(div().px(px(18.)).child(hint("Saving…")));
        }
        let enabled = !busy && f.picker.is_none() && f.selected.is_some();
        let machine = if f.mode == Mode::New && self.catalogue.targets.len() > 1 {
            Picker::Machine.row(&f.machine.name, cx)
        } else {
            row("fixed-machine", LucideIcon::Server, f.machine.name.clone())
        };
        let mut body = Fields::new("creation")
            .child(section("Machine"))
            .child(mobile::grouped_list().child(machine))
            .input("Name", &f.name, cx);
        if f.mode == Mode::Fork {
            body = body
                .input("New Git branch", &f.branch, cx)
                .child(hint(
                    "Starts a fresh conversation. Set a branch for a separate worktree based on the current commit.",
                ));
        }
        body = body.child(section("Working directory")).field(
            f.folder.read(cx).focus_handle(cx),
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().flex_1().min_w_0().child(input(&f.folder).w_full()))
                .child(self.button(
                    "directories",
                    LucideIcon::FolderOpen,
                    "Browse remote folders",
                    Self::directories,
                    cx,
                )),
        );
        if let Some(suggestions) = &f.directories {
            let mut dirs = mobile::grouped_list();
            for (i, path) in suggestions.directories.iter().enumerate() {
                let path = path.clone();
                dirs = dirs.child(row(("dir", i), LucideIcon::Folder, path.clone()).on_click(
                    cx.listener(move |s, _, _, cx| {
                        if let Some(form) = &mut s.creation {
                            form.folder
                                .update(cx, |f, cx| f.set_value_silent(path.clone(), cx));
                            form.directories = None;
                            cx.notify();
                        }
                    }),
                ));
            }
            body = body
                .child(div().mt(px(8.)).child(dirs))
                .when(suggestions.truncated, |d| {
                    d.child(hint("Type a longer path to narrow the results."))
                })
                .when(suggestions.directories.is_empty(), |d| {
                    d.child(hint("No folders match this path."))
                });
        }
        if f.mode == Mode::New {
            body = body.child(standalone_row(
                toggle_row(
                    "create-dir",
                    LucideIcon::FolderPlus,
                    "Create folder if missing",
                    f.create_directory,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    if let Some(f) = &mut s.creation {
                        f.create_directory = !f.create_directory;
                        cx.notify();
                    }
                })),
            ));
        }
        body = body.child(section("Coding tool"));
        if let Some(options) = &f.options {
            let mut tools = mobile::grouped_list();
            for tool in options
                .tools
                .iter()
                .filter_map(|t| HarnessId::from_str_id(t))
            {
                let tool_row = match AgentMark::get(Some(tool.as_str())) {
                    Some(mark) => row_with_icon(tool.as_str(), mark.icon(22.), tool.label()),
                    None => row(tool.as_str(), LucideIcon::SquareTerminal, tool.label()),
                };
                tools = tools.child(check(tool_row, Some(tool) == f.selected).on_click(
                    cx.listener(move |s, _, w, cx| {
                        s.dismiss_keyboard(w, cx);
                        if let Some(f) = &mut s.creation
                            && f.selected != Some(tool)
                        {
                            f.selected = Some(tool);
                            let conversation = f
                                .source
                                .as_ref()
                                .filter(|_| f.mode == Mode::Edit)
                                .and_then(|d| d.conversations.get(tool.as_str()))
                                .cloned()
                                .unwrap_or_default();
                            f.launch
                                .conversation
                                .update(cx, |c, cx| c.set_value_silent(conversation, cx));
                            cx.notify();
                        }
                    }),
                ));
            }
            body = body.child(tools);
            if options.tools.is_empty() {
                body = body.child(hint("No coding tools are available on this machine."));
            }
        } else if busy {
            body = body.child(hint("Checking installed tools…"))
        } else {
            body = body.child(mobile::grouped_list().child(
                row("retry", LucideIcon::RotateCw, "Retry loading tools").on_click(cx.listener(
                    |s, _, _, cx| {
                        if let Some(f) = &s.creation {
                            s.choose_machine(f.machine.clone(), cx)
                        }
                    },
                )),
            ));
        }
        body = body.child(standalone_row(
            row("advanced", LucideIcon::Settings2, "Launch settings")
                .child(
                    lucide_icon(if f.advanced {
                        LucideIcon::ChevronUp
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .size(px(18.))
                    .color(rgb(MUTED)),
                )
                .on_click(cx.listener(|s, _, w, cx| {
                    s.dismiss_keyboard(w, cx);
                    if let Some(f) = &mut s.creation {
                        f.advanced = !f.advanced;
                        cx.notify();
                    }
                })),
        ));
        if let Some(message) = f.provider_warning(cx) {
            body = body.child(hint(message));
        }
        if f.advanced {
            body = Self::launch_fields(body, f, cx);
        }
        if f.mode == Mode::Edit {
            if let Some(source) = &f.json {
                body = Fields::new("source").multiline("Session JSON", source, cx);
            }
            let label = if f.json.is_some() {
                "Return to form"
            } else {
                "Edit JSON source"
            };
            body = body.child(standalone_row(
                row("edit-source", LucideIcon::Braces, label)
                    .on_click(cx.listener(|s, _, w, cx| s.toggle_source(w, cx))),
            ));
        }
        let form = view.child(body.finish(
            keyboard && f.picker.is_none(),
            action("create-session", button, enabled).when(enabled, |d| {
                d.on_click(cx.listener(|s, _, w, cx| s.submit_creation(w, cx)))
            }),
            cx,
        ));
        // Keep edits and the form's scroll position while searching a long list.
        div().size_full().child(
            mobile::navigation_stack(
                "session-settings",
                usize::from(f.picker.is_some()),
                cx.listener(|s, _, w, cx| s.close_picker(w, cx)),
            )
            .child(form)
            .when_some(f.picker, |stack, picker| {
                stack.child(self.choose_setting(picker, f, cx))
            }),
        )
    }

    fn choose_setting(&self, picker: Picker, f: &Form, cx: &mut Context<Self>) -> Div {
        let title = picker.title();
        let list = match picker {
            Picker::Machine => {
                let targets = self.catalogue.targets.clone();
                let selected = targets.iter().position(|m| m == &f.machine);
                let names = targets.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
                mobile::searchable_picker(
                    title,
                    names,
                    selected,
                    cx.listener(move |s, &index: &usize, w, cx| {
                        s.close_picker(w, cx);
                        if selected != Some(index) {
                            w.haptic_feedback(HapticFeedback::Selection);
                            s.choose_machine(targets[index].clone(), cx);
                        }
                    }),
                )
            }
            Picker::Provider | Picker::Proxy => {
                let (current, choices) = f.profiles(picker);
                let mut names = vec!["None".to_owned()];
                let mut ids = vec![None];
                for (id, name) in choices {
                    names.push(name.clone());
                    ids.push(Some(id.clone()));
                }
                let selected = ids.iter().position(|id| id == current);
                mobile::searchable_picker(
                    title,
                    names,
                    selected,
                    cx.listener(move |s, &index: &usize, w, cx| {
                        s.close_picker(w, cx);
                        if let Some(form) = &mut s.creation
                            && selected != Some(index)
                        {
                            w.haptic_feedback(HapticFeedback::Selection);
                            if picker == Picker::Provider {
                                form.launch.provider = ids[index].clone();
                            } else {
                                form.launch.proxy = ids[index].clone();
                            }
                        }
                    }),
                )
            }
        };
        self.panel(title, Self::close_picker, cx)
            .child(div().flex_1().min_h_0().child(list))
    }

    fn launch_fields(mut view: Fields, f: &Form, cx: &mut Context<Self>) -> Fields {
        let launch = &f.launch;
        if f.mode == Mode::Edit {
            view = view.input("Resume conversation", &launch.conversation, cx);
            if let Some(source) = &f.source
                && let Some(tool) = f.selected
                && let Some(items) = source.remembered.get(tool.as_str())
            {
                let mut saved = mobile::grouped_list();
                for (i, id) in items.iter().enumerate() {
                    let value = id.clone();
                    saved = saved.child(
                        row(("conversation", i), LucideIcon::Clock, value.clone()).on_click(
                            cx.listener(move |s, _, _, cx| {
                                if let Some(form) = &s.creation {
                                    form.launch
                                        .conversation
                                        .update(cx, |f, cx| f.set_value_silent(value.clone(), cx));
                                    cx.notify();
                                }
                            }),
                        ),
                    );
                }
                view = view.child(div().mt(px(8.)).child(saved));
            }
            view = view.child(standalone_row(
                toggle_row(
                    "delivery",
                    LucideIcon::Send,
                    "Automatic delivery",
                    launch.delivery == DeliveryMode::Auto,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    if let Some(form) = &mut s.creation {
                        form.launch.delivery = match form.launch.delivery {
                            DeliveryMode::Auto => DeliveryMode::Manual,
                            DeliveryMode::Manual => DeliveryMode::Auto,
                        };
                        cx.notify();
                    }
                })),
            ));
        }
        for picker in [Picker::Provider, Picker::Proxy] {
            let (current, choices) = f.profiles(picker);
            if choices.is_empty() && current.is_none() {
                continue;
            }
            let name = current.as_ref().map_or("None", |value| {
                choices
                    .iter()
                    .find(|(id, _)| *id == value)
                    .map_or("Unavailable", |(_, name)| name.as_str())
            });
            view = view
                .child(section(picker.title()))
                .child(mobile::grouped_list().child(picker.row(name, cx)));
        }
        view = view
            .multiline("Instructions", &launch.instructions, cx)
            .input("Model", &launch.model, cx)
            .input("Mode", &launch.mode, cx)
            .input("Arguments", &launch.args, cx)
            .multiline("Environment variables · JSON", &launch.env, cx)
            .multiline("MCP servers · JSON", &launch.servers, cx);
        if let Some(tool) = f.selected {
            let p = preview_start_command(
                tool,
                optional(launch.instructions.read(cx).value()).as_deref(),
                optional(launch.model.read(cx).value()).as_deref(),
                launch.args.read(cx).value(),
                optional(launch.conversation.read(cx).value()).as_deref(),
            );
            view = view
                .child(section("Start command"))
                .child(hint(p.command))
                .when(!p.note.is_empty(), |d| d.child(hint(p.note)));
        }
        view
    }
}

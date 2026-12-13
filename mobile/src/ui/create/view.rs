use super::*;
use outpost_native_ui::agent_mark::AgentMark;
use outpost_protocol::provider::{
    ProviderApi, provider_compatibility_warning, provider_model_warning,
};

fn choice(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    name: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    check(row(id, icon, name), selected)
}

fn check(row: Stateful<Div>, selected: bool) -> Stateful<Div> {
    row.aria_selected(selected).when(selected, |d| {
        d.child(
            lucide_icon(LucideIcon::Check)
                .size(px(17.))
                .color(rgb(WHITE)),
        )
    })
}
impl Form {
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
    pub(in crate::ui) fn new_session(&self, cx: &mut Context<Self>) -> Div {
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
        let enabled = !busy && !f.choosing && f.selected.is_some();
        let mut machines = group();
        if f.mode != Mode::New || self.catalogue.targets.len() < 2 {
            machines = machines.child(row(
                "fixed-machine",
                LucideIcon::Server,
                f.machine.name.clone(),
            ));
        } else {
            for (i, m) in self.catalogue.targets.iter().enumerate() {
                if !f.choosing && &f.machine != m {
                    continue;
                }
                let target = m.clone();
                machines = machines.child(
                    row(("machine", i), LucideIcon::Server, m.name.clone())
                        .child(chevron())
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.dismiss_keyboard(w, cx);
                            if let Some(form) = &mut s.creation {
                                if form.choosing {
                                    s.choose_machine(target.clone(), cx)
                                } else {
                                    form.choosing = true;
                                    cx.notify()
                                }
                            }
                        })),
                );
            }
        }
        let mut body = div()
            .child(section("Machine"))
            .child(machines)
            .child(section("Name"))
            .child(input(&f.name).w_full());
        if f.mode == Mode::Fork {
            body = body
                .child(section("New Git branch"))
                .child(input(&f.branch).w_full())
                .child(hint(
                    "Starts a fresh conversation. Set a branch for a separate worktree based on the current commit.",
                ));
        }
        body = body.child(section("Working directory")).child(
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
            let mut dirs = group().mt(px(8.));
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
                .child(dirs)
                .when(suggestions.truncated, |d| {
                    d.child(hint("Type a longer path to narrow the results."))
                })
                .when(suggestions.directories.is_empty(), |d| {
                    d.child(hint("No folders match this path."))
                });
        }
        if f.mode == Mode::New {
            body = body.child(
                group().mt(px(10.)).child(
                    choice(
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
                ),
            );
        }
        body = body.child(section("Coding tool"));
        if let Some(options) = &f.options {
            let mut tools = group();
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
            body = body.child(group().child(
                row("retry", LucideIcon::RotateCw, "Retry loading tools").on_click(cx.listener(
                    |s, _, _, cx| {
                        if let Some(f) = &s.creation {
                            s.choose_machine(f.machine.clone(), cx)
                        }
                    },
                )),
            ));
        }
        body = body.child(
            group().mt(px(16.)).child(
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
            ),
        );
        if let Some(message) = f.provider_warning(cx) {
            body = body.child(hint(message));
        }
        if f.advanced {
            body = body.child(Self::launch_fields(f, cx));
        }
        if f.mode == Mode::Edit {
            if let Some(source) = &f.json {
                body = div()
                    .child(section("Session JSON"))
                    .child(text_box(source).w_full());
            }
            let label = if f.json.is_some() {
                "Return to form"
            } else {
                "Edit JSON source"
            };
            body = body.child(
                group().mt(px(12.)).child(
                    row("edit-source", LucideIcon::Braces, label)
                        .on_click(cx.listener(|s, _, w, cx| s.toggle_source(w, cx))),
                ),
            );
        }
        view.child(scroll("creation", body)).child(
            action("create-session", button, enabled)
                .mx(px(18.))
                .my(px(12.))
                .when(enabled, |d| {
                    d.on_click(cx.listener(|s, _, w, cx| s.submit_creation(w, cx)))
                }),
        )
    }

    fn launch_fields(f: &Form, cx: &mut Context<Self>) -> Div {
        let launch = &f.launch;
        let mut view = div();
        if f.mode == Mode::Edit {
            view = view
                .child(section("Resume conversation"))
                .child(input(&launch.conversation).w_full());
            if let Some(source) = &f.source
                && let Some(tool) = f.selected
                && let Some(items) = source.remembered.get(tool.as_str())
            {
                let mut saved = group().mt(px(8.));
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
                view = view.child(saved);
            }
            view = view.child(
                group().mt(px(10.)).child(
                    choice(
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
                ),
            );
        }
        if let Some(options) = &f.options {
            for provider in [true, false] {
                let (label, selected, icon) = if provider {
                    ("Provider", &launch.provider, LucideIcon::Server)
                } else {
                    ("Proxy", &launch.proxy, LucideIcon::Network)
                };
                let choices: Vec<_> = if provider {
                    options.providers.iter().map(|p| (&p.id, &p.name)).collect()
                } else {
                    options.proxies.iter().map(|p| (&p.id, &p.name)).collect()
                };
                if choices.is_empty() && selected.is_none() {
                    continue;
                }
                let mut list = group();
                for (i, (value, title)) in std::iter::once((None, "None".to_owned()))
                    .chain(
                        choices
                            .into_iter()
                            .map(|(id, name)| (Some(id.clone()), name.clone())),
                    )
                    .enumerate()
                {
                    list = list.child(
                        choice((label, i), icon, title, &value == selected).on_click(cx.listener(
                            move |s, _, _, cx| {
                                if let Some(f) = &mut s.creation {
                                    if provider {
                                        f.launch.provider = value.clone()
                                    } else {
                                        f.launch.proxy = value.clone()
                                    }
                                    cx.notify();
                                }
                            },
                        )),
                    );
                }
                view = view.child(section(label)).child(list);
            }
        }
        view = view
            .child(section("Instructions"))
            .child(text_box(&launch.instructions).w_full())
            .child(section("Model"))
            .child(input(&launch.model).w_full())
            .child(section("Mode"))
            .child(input(&launch.mode).w_full())
            .child(section("Arguments"))
            .child(input(&launch.args).w_full())
            .child(section("Environment variables · JSON"))
            .child(text_box(&launch.env).w_full())
            .child(section("MCP servers · JSON"))
            .child(text_box(&launch.servers).w_full());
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

//! Compact creation form. Server options and idempotent requests are shared
//! with Desktop. A machine change never reuses another machine's tool list.
use super::*;
use gpui::components::input;
use outpost_client::{auth::random_uuid, catalogue::Target};
use outpost_native_ui::agent_mark::AgentMark;
use outpost_protocol::{harness::HarnessId, session::SessionInput};

pub(super) struct Form {
    name: Entity<InputState>,
    folder: Entity<InputState>,
    machine: Target,
    choosing: bool,
    tools: Vec<HarnessId>,
    selected: Option<HarnessId>,
    pending: Option<(String, SessionInput, String)>,
}

impl Form {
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
}

fn label(text: &'static str) -> impl IntoElement {
    div()
        .text_size(px(14.))
        .text_color(rgb(MUTED))
        .mt(px(18.))
        .mb(px(8.))
        .child(text)
}

impl Phone {
    pub(super) fn begin_creation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(machine) = self.catalogue.targets.first().cloned() else {
            if self.job.is_none() {
                self.notice = Some("Connect a machine to this server first.".into());
                cx.notify();
            }
            return;
        };
        self.dismiss_keyboard(w, cx);
        let mut field = |hint: &'static str, limit| {
            cx.new(|cx| {
                InputState::new(cx)
                    .size(ComponentSize::Xl)
                    .placeholder(hint)
                    .max_length(limit)
                    .clearable(true)
            })
        };
        self.creation = Some(Form {
            name: field("Session name", 80),
            folder: field("~/workspace", 4096),
            machine: machine.clone(),
            choosing: false,
            tools: vec![],
            selected: None,
            pending: None,
        });
        self.page = Page::New;
        self.choose_machine(machine, cx);
    }

    fn choose_machine(&mut self, machine: Target, cx: &mut Context<Self>) {
        let (Some(account), Some(form)) = (self.account.clone(), &mut self.creation) else {
            return;
        };
        form.machine = machine.clone();
        form.choosing = false;
        form.tools.clear();
        form.selected = None;
        self.run(
            async move { account.tools(&machine).await },
            |s, tools, _| {
                if let Some(form) = &mut s.creation {
                    form.selected = tools.first().copied();
                    form.tools = tools;
                }
            },
            cx,
        );
    }

    pub(super) fn cancel_creation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() && self.creation.as_ref().is_some_and(|f| f.pending.is_some()) {
            return;
        }
        self.creation = None;
        self.back(w, cx);
    }

    fn submit_creation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        self.dismiss_keyboard(w, cx);
        let (Some(account), Some(form)) = (self.account.clone(), &mut self.creation) else {
            return;
        };
        let Some(tool) = form.selected else { return };
        let input = SessionInput {
            name: form.name.read(cx).value().trim().to_owned(),
            root_dir: form.folder.read(cx).value().trim().to_owned(),
            tool,
            create_directory: None,
            instructions: None,
            model: None,
            mode: None,
            mcp_servers: None,
            args: None,
            env: None,
            proxy: None,
            provider: None,
            fork: None,
        };
        if let Err(err) = input.validate() {
            self.notice = Some(err.to_string());
            cx.notify();
            return;
        }
        let id = form.request_id(&input);
        let machine = form.machine.clone();
        self.run(
            async move { account.create(machine, input, id).await },
            |s, choice, cx| {
                s.creation = None;
                s.enter_session(choice, StartPolicy::StartIfStopped, cx);
            },
            cx,
        );
    }

    pub(super) fn new_session(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = self.creation.as_ref().expect("creation page has a form");
        let busy = self.job.is_some();
        let pending = busy && form.pending.is_some() && form.selected.is_some();
        let enabled = !busy && form.selected.is_some() && !form.choosing;
        let mut machines = div()
            .flex()
            .flex_col()
            .rounded(px(14.))
            .overflow_hidden()
            .bg(rgb(BORDER));
        let expand = self.catalogue.targets.len() > 1;
        for (i, machine) in self.catalogue.targets.iter().enumerate() {
            if !form.choosing && machine != &form.machine {
                continue;
            }
            let target = machine.clone();
            machines = machines.child(
                div()
                    .id(("machine", i))
                    .flex()
                    .items_center()
                    .h(px(50.))
                    .px(px(14.))
                    .gap(px(12.))
                    .child(
                        lucide_icon(LucideIcon::Server)
                            .size(px(18.))
                            .color(rgb(MUTED)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(target.name.clone()),
                    )
                    .when(expand, |s| {
                        s.child(
                            lucide_icon(if form.choosing {
                                LucideIcon::ChevronRight
                            } else {
                                LucideIcon::ChevronDown
                            })
                            .size(px(18.))
                            .color(rgb(MUTED)),
                        )
                    })
                    .when(expand && !pending, |s| {
                        s.on_click(cx.listener(move |s, _, w, cx| {
                            s.dismiss_keyboard(w, cx);
                            if let Some(form) = &mut s.creation {
                                if form.choosing {
                                    s.choose_machine(target.clone(), cx)
                                } else {
                                    form.choosing = true;
                                    cx.notify()
                                }
                            }
                        }))
                    }),
            );
        }
        let mut tools = div().flex().flex_col().gap(px(6.));
        for &tool in &form.tools {
            let chosen = Some(tool) == form.selected;
            tools = tools.child(
                div()
                    .id(tool.as_str())
                    .aria_selected(chosen)
                    .h(px(52.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .px(px(14.))
                    .rounded(px(13.))
                    .border_1()
                    .border_color(rgb(if chosen { MUTED } else { BORDER }))
                    .bg(rgb(if chosen { BORDER } else { PANEL }))
                    .when_some(AgentMark::get(Some(tool.as_str())), |s, mark| {
                        s.child(mark.icon(22.))
                    })
                    .child(div().flex_1().child(tool.label()))
                    .when(chosen, |s| {
                        s.child(
                            lucide_icon(LucideIcon::Check)
                                .size(px(18.))
                                .color(rgb(WHITE)),
                        )
                    })
                    .when(!pending, |s| {
                        s.on_click(cx.listener(move |s, _, w, cx| {
                            s.dismiss_keyboard(w, cx);
                            if let Some(form) = &mut s.creation {
                                form.selected = Some(tool);
                                cx.notify()
                            }
                        }))
                    }),
            );
        }
        let body = div()
            .flex()
            .flex_col()
            .px(px(22.))
            .pb(px(18.))
            .flex_shrink_0()
            .child(label("Machine"))
            .child(machines)
            .child(label("Name"))
            .child(input(&form.name).w_full())
            .child(label("Working directory"))
            .child(input(&form.folder).w_full())
            .child(label("Coding tool"))
            .child(tools)
            .when(busy && !pending, |s| s.child("Checking installed tools…"))
            .when(!busy && form.tools.is_empty(), |s| {
                s.child(
                    div()
                        .id("retry-tools")
                        .h(px(44.))
                        .child("Try again")
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(form) = &s.creation {
                                s.choose_machine(form.machine.clone(), cx)
                            }
                        })),
                )
            });
        div()
            .flex()
            .flex_col()
            .size_full()
            .text_size(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .px(px(6.))
                    .h(px(62.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(self.button(
                        "cancel",
                        LucideIcon::ChevronLeft,
                        "Cancel",
                        Self::cancel_creation,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .text_center()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(18.))
                            .child("New session"),
                    )
                    .child(self.button(
                        "dismiss",
                        LucideIcon::KeyboardOff,
                        "Dismiss keyboard",
                        |s, w, cx| s.dismiss_keyboard(w, cx),
                        cx,
                    )),
            )
            .when_some(self.notice.clone(), |s, msg| s.child(self.banner(msg, cx)))
            .child(
                div()
                    .id("creation")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(
                div()
                    .id("create-session")
                    .flex()
                    .items_center()
                    .justify_center()
                    .mx(px(22.))
                    .my(px(12.))
                    .h(px(52.))
                    .flex_shrink_0()
                    .rounded(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(rgb(if enabled { WHITE } else { BORDER }))
                    .text_color(rgb(if enabled { BLACK } else { MUTED }))
                    .child(if pending {
                        "Creating…"
                    } else {
                        "Create and start"
                    })
                    .when(enabled, |s| {
                        s.on_click(cx.listener(|s, _, w, cx| s.submit_creation(w, cx)))
                    }),
            )
    }
}

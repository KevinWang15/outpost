//! Session TODO is shared with every viewer. Loading a pending prompt only
//! appends to the local draft. Sending still requires an explicit tap.
use super::{controls::*, *};
use gpui::components::ToastItem;
use outpost_client::{ServiceError, auth::random_uuid, session};
use outpost_protocol::session::{
    MAX_TODO_PROMPT_CHARS, MAX_TODO_PROMPTS, MAX_TODO_SCRATCHPAD_CHARS, SessionTodo,
    SessionTodoInput, SessionTodoPrompt,
};

pub(super) struct Notes {
    baseline: SessionTodo,
    undo: Option<ToastItem>,
    pad: Field<TextBoxState>,
    prompts: Vec<(String, Field<TextBoxState>)>,
}

impl Notes {
    pub(super) fn new(todo: SessionTodo, cx: &mut Context<Phone>) -> Self {
        Self {
            pad: multiline(
                "Notes shared across devices",
                &todo.scratchpad,
                MAX_TODO_SCRATCHPAD_CHARS,
                5,
                cx,
            ),
            prompts: todo
                .prompts
                .iter()
                .map(|p| (p.id.clone(), prompt(&p.text, cx)))
                .collect(),
            baseline: todo,
            undo: None,
        }
    }
    fn snapshot(&self, cx: &App) -> SessionTodoInput {
        SessionTodoInput {
            scratchpad: self.pad.read(cx).value().to_owned(),
            prompts: self
                .prompts
                .iter()
                .map(|(id, e)| SessionTodoPrompt {
                    id: id.clone(),
                    text: e.read(cx).value().to_owned(),
                })
                .collect(),
        }
    }
    pub(super) fn changed(&self, cx: &App) -> bool {
        let now = self.snapshot(cx);
        self.baseline.scratchpad != now.scratchpad || self.baseline.prompts != now.prompts
    }
}

fn prompt(text: &str, cx: &mut Context<Phone>) -> Field<TextBoxState> {
    multiline("Write a prompt", text, MAX_TODO_PROMPT_CHARS, 3, cx)
}

impl Phone {
    pub(super) fn open_notes(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((account, remote)) = self.remote_session() else {
            return;
        };
        self.dismiss_keyboard(w, cx);
        self.page = Page::Todo;
        self.run(
            async move { session::todo(account.request(remote.todo()).await?) },
            |s, notes, cx| {
                s.note_count(&notes);
                s.todo = Some(Notes::new(notes, cx));
            },
            cx,
        )
    }
    fn note_count(&mut self, todo: &SessionTodo) {
        if let Some(choice) = &mut self.selected {
            choice.pending_prompts = todo.pending_prompt_count();
            if let Some(row) = self
                .catalogue
                .sessions
                .iter_mut()
                .find(|v| v.id == choice.id)
            {
                row.pending_prompts = choice.pending_prompts;
            }
        }
    }
    fn save_notes(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        self.dismiss_keyboard(w, cx);
        let Some((account, remote)) = self.remote_session() else {
            return;
        };
        let Some(notes) = &self.todo else { return };
        if !notes.changed(cx) {
            self.close_panel(w, cx);
            return;
        }
        let input = notes.snapshot(cx);
        let baseline = notes.baseline.clone();
        self.run(
            async move {
                let call = remote.save_todo(&input)?;
                // TODO has no revision field. Check for edits since the panel opened
                // before replacing the document, and keep the user's edits on failure.
                if session::todo(account.request(remote.todo()).await?)? != baseline {
                    return Err(ServiceError::new(
                        "This TODO changed on another device. Copy your edits and reopen it before saving.",
                    ));
                }
                session::todo(account.request(call).await?)
            },
            |s, todo, _| {
                s.note_count(&todo);
                s.todo = None;
                s.page = Page::Menu;
            },
            cx,
        )
    }

    fn use_prompt(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(notes) = &self.todo else { return };
        let Some((_, editor)) = notes.prompts.get(index) else {
            return;
        };
        let text = editor.read(cx).value().to_owned();
        if text.trim().is_empty() {
            return;
        }
        let prior = self.draft.read(cx).value();
        let draft = if prior.is_empty() {
            text
        } else {
            format!("{prior}\n{text}")
        };
        self.draft.update(cx, |e, cx| e.set_value(draft, cx));
        if notes.changed(cx) {
            self.notice = Some("Added to your draft. Save your changes before leaving.".into());
            cx.notify();
        } else {
            self.todo = None;
            self.page = Page::Terminal;
            self.compose(w, cx);
        }
    }

    fn remove_prompt(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        let Some(notes) = &mut self.todo else { return };
        let removed = notes.prompts.remove(index);
        let id = removed.1.entity_id().as_u64();
        let phone = cx.weak_entity();
        notes.undo = Some(
            ToastItem::new(id, "Prompt removed").action("Undo", move |_, cx| {
                let _ = phone.update(cx, |s, cx| {
                    if let Some(notes) = &mut s.todo {
                        notes.prompts.insert(index, removed.clone());
                        cx.notify();
                    }
                });
            }),
        );
        cx.notify();
    }

    pub(super) fn notes_view(&self, keyboard: bool, cx: &mut Context<Self>) -> Div {
        let panel = self.panel("Session TODO", cx);
        let busy = self.job.is_some();
        let Some(notes) = &self.todo else {
            return panel.child(div().px(px(20.)).child(hint(if busy {
                "Loading…"
            } else {
                "Return to session actions to try again."
            })));
        };
        if busy {
            return panel.child(div().px(px(20.)).child(hint("Saving…")));
        }
        let mut body = Fields::new("session-todo")
            .multiline("Scratch pad", &notes.pad, cx)
            .child(section("Pending prompts"));
        for (i, (_, edit)) in notes.prompts.iter().enumerate() {
            body = body
                .field(edit.read(cx).focus_handle(cx), edit.view(cx))
                .child(
                    div().mb(px(10.)).child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id(("compose-prompt", i))
                                    .px(px(6.))
                                    .h(px(44.))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .text_size(px(14.))
                                    .child(
                                        lucide_icon(LucideIcon::SquarePen)
                                            .size(px(16.))
                                            .color(rgb(TEXT)),
                                    )
                                    .child("Add to draft")
                                    .on_click(
                                        cx.listener(move |s, _, w, cx| s.use_prompt(i, w, cx)),
                                    ),
                            )
                            .child(
                                div()
                                    .id(("remove-prompt", i))
                                    .aria_label("Remove prompt")
                                    .size(px(44.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        lucide_icon(LucideIcon::Trash)
                                            .size(px(17.))
                                            .color(rgb(MUTED)),
                                    )
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.remove_prompt(i, w, cx);
                                    })),
                            ),
                    ),
                );
        }
        if notes.prompts.len() < MAX_TODO_PROMPTS {
            body = body.child(mobile::grouped_list().child(
                row("add-prompt", LucideIcon::Plus, "Add prompt").on_click(cx.listener(
                    |s, _, w, cx| {
                        if let Some(t) = &mut s.todo {
                            let editor = prompt("", cx);
                            editor.read(cx).focus_handle(cx).focus(w, cx);
                            if s.editor.native.is_none() {
                                w.request_virtual_keyboard();
                            }
                            t.undo = None;
                            t.prompts.push((random_uuid(), editor));
                            cx.notify();
                        }
                    },
                )),
            ));
        }
        if let Some(undo) = notes.undo.clone() {
            body = body.overlay(mobile::snackbar(
                "removed",
                undo,
                cx.listener(|s, _, _, cx| {
                    if let Some(notes) = &mut s.todo {
                        notes.undo = None;
                        cx.notify();
                    }
                }),
            ));
        }
        panel.child(
            body.finish(
                keyboard,
                action("save-notes", "Save", true)
                    .on_click(cx.listener(|s, _, w, cx| s.save_notes(w, cx))),
                cx,
            ),
        )
    }
}

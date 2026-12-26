use super::*;
use gpui::icons::{Icon, IconSize};
use outpost_protocol::session::{
    MAX_TODO_PROMPTS, MAX_TODO_PROMPT_CHARS, MAX_TODO_SCRATCHPAD_CHARS, SessionTodo,
    SessionTodoInput, SessionTodoPrompt, count_pending_prompts,
};
use std::time::Duration;

const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(500);
const AUTOSAVE_MAX_WAIT: Duration = Duration::from_millis(3_000);
const PENDING_BADGE_TOOLTIP_DELAY: Duration = Duration::from_millis(450);
const TODO_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘⇧L"
} else {
    "Ctrl+Shift+L"
};

pub(super) fn pending_prompts_tooltip(count: u32, with_shortcut: bool, clickable: bool) -> String {
    let noun = if count == 1 { "prompt" } else { "prompts" };
    if with_shortcut && clickable {
        format!("{count} pending {noun} in Session TODO · Click or press {TODO_SHORTCUT}")
    } else if with_shortcut {
        format!("{count} pending {noun} in Session TODO ({TODO_SHORTCUT})")
    } else {
        format!("{count} pending {noun} in Session TODO")
    }
}

/// Lowkey inline badge showing how many non-empty pending prompts a session has queued.
pub(super) fn pending_prompts_badge(
    id: impl Into<ElementId>,
    count: u32,
    active: bool,
    tooltip: Option<String>,
) -> Option<Stateful<Div>> {
    if count == 0 {
        return None;
    }
    let fg = if active { 0xd4d4d8 } else { 0x9a9aa2 };
    let bg = if active { rgba(0xffffff12) } else { rgba(0xffffff0c) };
    let border = if active { rgba(0xffffff1c) } else { rgba(0xffffff14) };
    Some(
        row()
            .id(id)
            .flex_none()
            .h(px(17.))
            .px(px(5.))
            .gap(px(3.))
            .rounded(px(4.))
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_color(rgb(fg))
            .when_some(tooltip, |el, tip| {
                el.tooltip(move |w, cx| Tooltip::text(tip.clone(), w, cx))
                    .tooltip_show_delay(PENDING_BADGE_TOOLTIP_DELAY)
            })
            .child(lucide_icon(LucideIcon::ListTodo).size(px(10.5)))
            .child(
                div()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .child(count.to_string()),
            ),
    )
}

fn random_prompt_id() -> String {
    let mut raw = [0u8; 16];
    let _ = getrandom::fill(&mut raw);
    let mut out = String::with_capacity(34);
    out.push_str("p-");
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in raw {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(super) struct PromptRow {
    pub(super) uid: u64,
    pub(super) id: String,
    pub(super) input: Entity<AutoGrowInputState>,
    _sub: Subscription,
}

pub(super) struct SessionTodoState {
    pub(super) open: bool,
    pub(super) pane: Option<Id>,
    pub(super) title: String,
    pub(super) scratchpad: Entity<AutoGrowInputState>,
    pub(super) prompts: Vec<PromptRow>,
    pub(super) loading: bool,
    pub(super) loaded: bool,
    pub(super) dirty: bool,
    pub(super) saving: bool,
    pub(super) saved_once: bool,
    pub(super) error: String,
    pub(super) load_seq: u64,
    pub(super) save_seq: u64,
    debounce_gen: u64,
    max_wait_gen: Option<u64>,
    pub(super) in_flight: HashMap<Id, u64>,
    pending_save: HashMap<Id, SessionTodoInput>,
    next_uid: u64,
    scroll: ScrollHandle,
    focus: FocusHandle,
    #[cfg(feature = "ui-tests")]
    delete_bounds: Arc<std::sync::Mutex<HashMap<u64, Bounds<Pixels>>>>,
    #[cfg(feature = "ui-tests")]
    empty_placeholder_bounds: Arc<std::sync::Mutex<Option<Bounds<Pixels>>>>,
    #[cfg(feature = "ui-tests")]
    add_prompt_bounds: Arc<std::sync::Mutex<Option<Bounds<Pixels>>>>,
    #[cfg(feature = "ui-tests")]
    pub(super) badge_bounds: Arc<std::sync::Mutex<HashMap<String, Bounds<Pixels>>>>,
}

impl SessionTodoState {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        let scratchpad = cx.new(|cx| {
            AutoGrowInputState::new(cx)
                .min_rows(4)
                .max_rows(12)
                .size(ComponentSize::Sm)
                .max_length(MAX_TODO_SCRATCHPAD_CHARS)
                .placeholder("Notes, links, checklists, or context for this session…")
        });
        cx.subscribe(&scratchpad, |s: &mut Workspace, _, e: &TextBoxEvent, cx| {
            if matches!(e, TextBoxEvent::Change(_)) && s.todo.open && s.todo.loaded {
                s.schedule_session_todo_save(cx);
            }
        })
        .detach();
        Self {
            open: false,
            pane: None,
            title: String::new(),
            scratchpad,
            prompts: Vec::new(),
            loading: false,
            loaded: false,
            dirty: false,
            saving: false,
            saved_once: false,
            error: String::new(),
            load_seq: 0,
            save_seq: 0,
            debounce_gen: 0,
            max_wait_gen: None,
            in_flight: HashMap::new(),
            pending_save: HashMap::new(),
            next_uid: 1,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            #[cfg(feature = "ui-tests")]
            delete_bounds: Arc::new(std::sync::Mutex::new(HashMap::new())),
            #[cfg(feature = "ui-tests")]
            empty_placeholder_bounds: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(feature = "ui-tests")]
            add_prompt_bounds: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(feature = "ui-tests")]
            badge_bounds: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    pub(super) fn forget_pane(&mut self, id: Id) {
        self.in_flight.remove(&id);
        self.pending_save.remove(&id);
    }

    fn alloc_uid(&mut self) -> u64 {
        let uid = self.next_uid;
        self.next_uid += 1;
        uid
    }

    fn make_prompt_row(
        &mut self,
        id: String,
        text: String,
        cx: &mut Context<Workspace>,
    ) -> PromptRow {
        let uid = self.alloc_uid();
        let input = cx.new(|cx| {
            AutoGrowInputState::new(cx)
                .min_rows(1)
                .max_rows(8)
                .size(ComponentSize::Sm)
                .max_length(MAX_TODO_PROMPT_CHARS)
                .placeholder("Write a prompt to type into this session later…")
                .default_value(text)
        });
        let sub = cx.subscribe(&input, |s: &mut Workspace, _, e: &TextBoxEvent, cx| {
            if matches!(e, TextBoxEvent::Change(_)) && s.todo.open && s.todo.loaded {
                s.schedule_session_todo_save(cx);
            }
        });
        PromptRow {
            uid,
            id,
            input,
            _sub: sub,
        }
    }

    fn snapshot(&self, cx: &App) -> SessionTodoInput {
        SessionTodoInput {
            scratchpad: self.scratchpad.read(cx).value().to_owned(),
            prompts: self
                .prompts
                .iter()
                .map(|row| SessionTodoPrompt {
                    id: row.id.clone(),
                    text: row.input.read(cx).value().to_owned(),
                })
                .collect(),
        }
    }
}

impl Workspace {
    pub(super) fn session_todo_menu_entry(&self, id: Id, cx: &Context<Self>) -> MenuEntry {
        let entry = MenuEntry::item_with_icon(
            "Session TODO…",
            LucideIcon::ListTodo,
            cx.listener(move |s, _, w, cx| s.open_session_todo(id, w, cx)),
        );
        if self.tabs.get(self.current).map(|tab| tab.active) == Some(id) {
            entry.with_shortcut(TODO_SHORTCUT)
        } else {
            entry
        }
    }

    pub(super) fn open_session_todo(
        &mut self,
        id: Id,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_managed(id, cx) {
            return;
        }
        // Flush any unsaved edits on a previously open session TODO before switching.
        if self.todo.open && self.todo.pane != Some(id) {
            self.flush_session_todo(cx);
        }
        if self.info.open {
            self.info.open = false;
            self.info.pane = None;
            self.info.reveal_secrets = false;
        }
        if self.deliveries.open {
            self.deliveries.reset();
        }
        self.select(id, w, cx);
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        let title = picker::split_session_title(&pane.read(cx).title).0.to_owned();
        self.overlay = None;
        self.todo.open = true;
        self.todo.pane = Some(id);
        self.todo.title = if title.is_empty() {
            pane.read(cx).title.clone()
        } else {
            title
        };
        self.todo.loading = true;
        self.todo.loaded = false;
        self.todo.dirty = false;
        self.todo.saving = self.todo.in_flight.contains_key(&id);
        self.todo.saved_once = false;
        self.todo.debounce_gen += 1;
        self.todo.max_wait_gen = None;
        self.todo.error.clear();
        self.todo.prompts.clear();
        self.todo
            .scratchpad
            .update(cx, |s, cx| s.set_value_silent("", cx));
        self.todo.load_seq += 1;
        let seq = self.todo.load_seq;
        pane.read(cx).command("sessionTodo", json!({ "seq": seq }));
        self.todo.focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn close_session_todo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.todo.open {
            return;
        }
        self.flush_session_todo(cx);
        self.todo.open = false;
        self.todo.pane = None;
        self.restore_focus(w, cx);
        cx.notify();
    }

    pub(super) fn toggle_session_todo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.todo.open {
            self.close_session_todo(w, cx);
            return;
        }
        let Some(id) = self.tabs.get(self.current).map(|t| t.active) else {
            return;
        };
        if self.is_managed(id, cx) {
            self.open_session_todo(id, w, cx);
        } else {
            self.show_toast(
                Some(id),
                "Session TODO is only available for managed Outpost sessions.".into(),
                false,
                cx,
            );
        }
    }

    pub(super) fn reload_session_todo(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.todo.pane else {
            return;
        };
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        self.todo.loading = true;
        self.todo.error.clear();
        self.todo.load_seq += 1;
        let seq = self.todo.load_seq;
        pane.read(cx).command("sessionTodo", json!({ "seq": seq }));
        cx.notify();
    }

    pub(super) fn schedule_session_todo_save(&mut self, cx: &mut Context<Self>) {
        self.todo.dirty = true;
        self.todo.error.clear();
        self.todo.debounce_gen += 1;
        let debounce_gen = self.todo.debounce_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE_DEBOUNCE).await;
            let _ = this.update(cx, |s, cx| {
                if s.todo.debounce_gen == debounce_gen && s.todo.dirty && s.todo.loaded {
                    s.flush_session_todo(cx);
                }
            });
        })
        .detach();

        // Max-wait activation: even during continuous typing, persist at least once every 3s.
        if self.todo.max_wait_gen.is_none() {
            let max_gen = debounce_gen;
            self.todo.max_wait_gen = Some(max_gen);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(AUTOSAVE_MAX_WAIT).await;
                let _ = this.update(cx, |s, cx| {
                    if s.todo.max_wait_gen == Some(max_gen) && s.todo.dirty && s.todo.loaded {
                        s.flush_session_todo(cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn flush_session_todo(&mut self, cx: &mut Context<Self>) {
        self.todo.debounce_gen += 1;
        self.todo.max_wait_gen = None;
        if !self.todo.dirty || !self.todo.loaded {
            return;
        }
        let Some(id) = self.todo.pane else {
            return;
        };
        let input = self.todo.snapshot(cx);
        // Single-flight serialization per session: never overlap two PUTs for the same session.
        if self.todo.in_flight.contains_key(&id) {
            self.todo.pending_save.insert(id, input);
            self.todo.saving = true;
            cx.notify();
            return;
        }
        self.dispatch_session_todo_save(id, input, cx);
    }

    pub(super) fn set_pane_pending_prompts(&mut self, id: Id, count: u32, cx: &mut Context<Self>) {
        if let Some(pane) = self.panes.get(&id).cloned() {
            let changed = pane.update(cx, |p, cx| {
                if p.pending_prompts != count {
                    p.pending_prompts = count;
                    cx.notify();
                    true
                } else {
                    false
                }
            });
            if changed {
                cx.notify();
            }
        }
    }

    pub(super) fn sync_pane_pending_prompts(&mut self, cx: &mut Context<Self>) {
        let counts: HashMap<&str, u32> = items(&self.accounts["sessions"])
            .iter()
            .filter_map(|v| {
                let id = v["id"].as_str()?;
                let count = v["pendingPrompts"].as_u64().unwrap_or(0) as u32;
                Some((id, count))
            })
            .collect();
        if counts.is_empty() {
            return;
        }
        let mut any_changed = false;
        let panes: Vec<(Id, Entity<Pane>)> = self
            .panes
            .iter()
            .map(|(&id, p)| (id, p.clone()))
            .collect();
        for (id, pane) in panes {
            if self.todo.in_flight.contains_key(&id) || self.todo.pending_save.contains_key(&id) {
                continue;
            }
            let next = {
                let p = pane.read(cx);
                p.session_key
                    .as_deref()
                    .and_then(|key| counts.get(key).copied())
            };
            if let Some(count) = next {
                let changed = pane.update(cx, |p, cx| {
                    if p.pending_prompts != count {
                        p.pending_prompts = count;
                        cx.notify();
                        true
                    } else {
                        false
                    }
                });
                any_changed |= changed;
            }
        }
        if any_changed {
            cx.notify();
        }
    }

    pub(super) fn session_pending_prompts(&self, session_key: &str, cx: &App) -> u32 {
        if let Some((_, pane)) = self
            .panes
            .iter()
            .find(|(_, p)| p.read(cx).session_key.as_deref() == Some(session_key))
        {
            return pane.read(cx).pending_prompts;
        }
        items(&self.accounts["sessions"])
            .iter()
            .find(|v| v["id"].as_str() == Some(session_key))
            .and_then(|v| v["pendingPrompts"].as_u64())
            .unwrap_or(0) as u32
    }

    fn dispatch_session_todo_save(
        &mut self,
        id: Id,
        input: SessionTodoInput,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.panes.get(&id).cloned() else {
            self.todo.in_flight.remove(&id);
            self.todo.pending_save.remove(&id);
            if self.todo.pane == Some(id) {
                self.todo.saving = false;
            }
            return;
        };
        let count = count_pending_prompts(&input.prompts);
        self.set_pane_pending_prompts(id, count, cx);
        self.todo.save_seq += 1;
        let seq = self.todo.save_seq;
        if self.todo.pane == Some(id) {
            self.todo.dirty = false;
            self.todo.saving = true;
            self.todo.error.clear();
        }
        self.todo.in_flight.insert(id, seq);
        pane.read(cx)
            .command("saveSessionTodo", json!({ "seq": seq, "input": input }));
        cx.notify();
    }

    pub(super) fn add_todo_prompt(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.todo.loaded || self.todo.prompts.len() >= MAX_TODO_PROMPTS {
            return;
        }
        let id = random_prompt_id();
        let row = self.todo.make_prompt_row(id, String::new(), cx);
        let focus_handle = row.input.read(cx).focus_handle(cx);
        self.todo.prompts.push(row);
        self.todo.dirty = true;
        self.todo.debounce_gen += 1;
        self.flush_session_todo(cx);
        focus_handle.focus(w, cx);
        cx.notify();
    }

    pub(super) fn delete_todo_prompt(&mut self, uid: u64, cx: &mut Context<Self>) {
        let before = self.todo.prompts.len();
        self.todo.prompts.retain(|row| row.uid != uid);
        if self.todo.prompts.len() != before {
            self.todo.dirty = true;
            self.todo.debounce_gen += 1;
            self.flush_session_todo(cx);
            cx.notify();
        }
    }

    pub(super) fn type_in_todo_prompt(
        &mut self,
        uid: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.todo.pane else {
            return;
        };
        let Some(text) = self
            .todo
            .prompts
            .iter()
            .find(|row| row.uid == uid)
            .map(|row| row.input.read(cx).value().to_owned())
        else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let Some(pane) = self.panes.get(&id).cloned() else {
            return;
        };
        if pane.read(cx).connection != ConnectionState::Connected {
            self.show_toast(
                Some(id),
                "Connect the terminal before typing in a prompt.".into(),
                false,
                cx,
            );
            return;
        }
        self.flush_session_todo(cx);
        self.todo.open = false;
        self.todo.pane = None;
        self.select(id, w, cx);
        pane.update(cx, |p, cx| p.paste(text, cx));
        self.show_toast(Some(id), "Typed prompt into terminal".into(), false, cx);
        cx.notify();
    }

    pub(super) fn handle_session_todo(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        if !self.todo.open || self.todo.pane != Some(id) {
            return;
        }
        if e["seq"].as_u64() != Some(self.todo.load_seq) {
            return;
        }
        let todo = SessionTodo {
            scratchpad: strval(e, "scratchpad"),
            prompts: items(&e["prompts"])
                .iter()
                .filter_map(|item| {
                    let pid = item["id"].as_str()?.to_owned();
                    let text = item["text"].as_str().unwrap_or("").to_owned();
                    Some(SessionTodoPrompt { id: pid, text })
                })
                .collect(),
            updated_at: e["updatedAt"].as_str().map(str::to_owned),
        };
        self.apply_session_todo(todo, cx);
    }

    pub(super) fn apply_session_todo(&mut self, todo: SessionTodo, cx: &mut Context<Self>) {
        let count = todo.pending_prompt_count();
        if let Some(id) = self.todo.pane {
            self.set_pane_pending_prompts(id, count, cx);
        }
        self.todo
            .scratchpad
            .update(cx, |s, cx| s.set_value_silent(todo.scratchpad, cx));
        self.todo.prompts = todo
            .prompts
            .into_iter()
            .map(|item| self.todo.make_prompt_row(item.id, item.text, cx))
            .collect();
        self.todo.loading = false;
        self.todo.loaded = true;
        self.todo.dirty = false;
        self.todo.saving = self
            .todo
            .pane
            .is_some_and(|id| self.todo.in_flight.contains_key(&id));
        self.todo.debounce_gen += 1;
        self.todo.max_wait_gen = None;
        self.todo.error.clear();
        cx.notify();
    }

    pub(super) fn handle_session_todo_saved(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        let Some(seq) = e["seq"].as_u64() else {
            return;
        };
        if self.todo.in_flight.get(&id) != Some(&seq) {
            return;
        }
        self.todo.in_flight.remove(&id);
        if let Some(pending_input) = self.todo.pending_save.remove(&id) {
            self.dispatch_session_todo_save(id, pending_input, cx);
            return;
        }
        if self.todo.pane == Some(id) {
            self.todo.saving = false;
            if !self.todo.dirty {
                self.todo.saved_once = true;
            }
            self.todo.error.clear();
            cx.notify();
        }
    }

    pub(super) fn handle_session_todo_error(&mut self, id: Id, e: &Value, cx: &mut Context<Self>) {
        let kind = e["kind"].as_str().unwrap_or("");
        let seq = e["seq"].as_u64();
        let message = strval(e, "message");
        if kind == "save" && seq.is_some_and(|s| self.todo.in_flight.get(&id) == Some(&s)) {
            self.todo.in_flight.remove(&id);
            self.todo.pending_save.remove(&id);
            if self.todo.pane == Some(id) {
                self.todo.saving = false;
                self.todo.dirty = true;
                self.todo.error = if message.is_empty() {
                    "Could not save session TODO.".into()
                } else {
                    message
                };
                cx.notify();
            }
            return;
        }
        if !self.todo.open || self.todo.pane != Some(id) {
            return;
        }
        if kind == "load" && seq == Some(self.todo.load_seq) {
            self.todo.loading = false;
            self.todo.error = if message.is_empty() {
                "Could not load session TODO.".into()
            } else {
                message
            };
            cx.notify();
        }
    }

    pub(super) fn session_todo_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.todo.open {
            return None;
        }
        let pane_id = self.todo.pane?;
        let connected = self
            .panes
            .get(&pane_id)
            .is_some_and(|p| p.read(cx).connection == ConnectionState::Connected);
        let prompt_count = self.todo.prompts.len();
        let at_limit = prompt_count >= MAX_TODO_PROMPTS;

        let status_badge: Option<AnyElement> = if self.todo.loading {
            Some(
                row()
                    .gap(px(5.))
                    .child(
                        Icon::new(LucideIcon::LoaderCircle)
                            .size(IconSize::Xs)
                            .color(rgb(MUTED))
                            .spin(),
                    )
                    .child(text("Loading…", 12., MUTED))
                    .into_any_element(),
            )
        } else if self.todo.saving {
            Some(
                row()
                    .gap(px(5.))
                    .child(
                        Icon::new(LucideIcon::LoaderCircle)
                            .size(IconSize::Xs)
                            .color(rgb(MUTED))
                            .spin(),
                    )
                    .child(text("Saving…", 12., MUTED))
                    .into_any_element(),
            )
        } else if self.todo.dirty {
            Some(text("Unsaved", 12., MUTED).into_any_element())
        } else if self.todo.saved_once {
            Some(
                row()
                    .gap(px(4.))
                    .child(
                        lucide_icon(LucideIcon::Check)
                            .size(px(12.))
                            .text_color(rgb(0x4ade80)),
                    )
                    .child(text("Saved", 12., 0x86efac))
                    .into_any_element(),
            )
        } else {
            None
        };

        let header = row()
            .px(px(16.))
            .py(px(12.))
            .gap(px(10.))
            .border_b_1()
            .border_color(rgb(0x252525))
            .child(
                div()
                    .size(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .bg(rgb(0x1e1e1e))
                    .border_1()
                    .border_color(rgb(0x2d2d2d))
                    .child(
                        lucide_icon(LucideIcon::ListTodo)
                            .size(px(15.))
                            .text_color(rgb(TEXT)),
                    ),
            )
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        text("Session TODO", 14., TEXT)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .when(!self.todo.title.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .child(self.todo.title.clone()),
                        )
                    }),
            )
            .children(status_badge)
            .child(icon("close-session-todo", LucideIcon::X, cx, |s, w, cx| {
                s.close_session_todo(w, cx);
            }));

        let error_banner = (!self.todo.error.is_empty()).then(|| {
            let loaded = self.todo.loaded;
            row()
                .mx(px(16.))
                .mt(px(12.))
                .px(px(12.))
                .py(px(9.))
                .gap(px(8.))
                .rounded(px(8.))
                .bg(rgb(0x2a1414))
                .border_1()
                .border_color(rgb(0x5c2626))
                .child(
                    lucide_icon(LucideIcon::CircleExclamationPoint)
                        .size(px(15.))
                        .text_color(rgb(0xf87171)),
                )
                .child(text(self.todo.error.clone(), 12.5, 0xfecaca).flex_1())
                .child(
                    Button::new("todo-retry")
                        .secondary()
                        .size(ComponentSize::Xs)
                        .label("Retry")
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if loaded {
                                s.flush_session_todo(cx);
                            } else {
                                s.reload_session_todo(cx);
                            }
                        })),
                )
        });

        let scratchpad_section = col()
            .gap(px(8.))
            .child(
                row()
                    .gap(px(6.))
                    .child(
                        lucide_icon(LucideIcon::NotebookPen)
                            .size(px(14.))
                            .text_color(rgb(MUTED)),
                    )
                    .child(
                        text("Scratch pad", 13., TEXT)
                            .font_weight(FontWeight::MEDIUM),
                    ),
            )
            .child(
                auto_grow_input(&self.todo.scratchpad)
                    .w_full()
                    .bg(rgb(0x0b0b0b))
                    .border_color(rgb(0x2c2c2c)),
            );

        let prompt_rows: Vec<AnyElement> = self
            .todo
            .prompts
            .iter()
            .map(|prompt| {
                let uid = prompt.uid;
                let has_text = !prompt.input.read(cx).value().is_empty();
                let can_type = connected && has_text;
                let type_in_btn = Button::new(("todo-type-in", uid))
                    .secondary()
                    .size(ComponentSize::Sm)
                    .leading_icon(LucideIcon::CornerDownLeft)
                    .label("Type In")
                    .disabled(!can_type)
                    .tooltip_text(if !connected {
                        "Connect the terminal to type in this prompt"
                    } else if !has_text {
                        "Write a prompt first"
                    } else {
                        "Type this prompt into the terminal"
                    })
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.type_in_todo_prompt(uid, w, cx);
                    }));
                let delete_trigger = Button::new(("todo-delete-btn", uid))
                    .outline()
                    .size(ComponentSize::Sm)
                    .leading_icon(LucideIcon::Trash)
                    .label("Delete")
                    .text_color(rgb(0xf87171));
                let delete_confirm = popconfirm(
                    ("todo-delete-confirm", uid),
                    "Delete this prompt?",
                    delete_trigger,
                )
                .description("This pending prompt will be removed from this session.")
                .destructive(true)
                .confirm_label("Delete")
                .cancel_label("Cancel")
                .anchor(Anchor::TopRight)
                .on_confirm(cx.listener(move |s, _, _, cx| {
                    s.delete_todo_prompt(uid, cx);
                }));

                #[cfg(feature = "ui-tests")]
                let delete_bounds = self.todo.delete_bounds.clone();
                let delete_wrap = {
                    let wrap = div().relative().child(delete_confirm);
                    #[cfg(feature = "ui-tests")]
                    let wrap = wrap.child(
                        canvas(
                            move |bounds, _, _| {
                                delete_bounds.lock().unwrap().insert(uid, bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    );
                    wrap
                };

                div()
                    .id(("todo-prompt-row", uid))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        div().flex_1().min_w_0().child(
                            auto_grow_input(&prompt.input)
                                .w_full()
                                .bg(rgb(0x0b0b0b))
                                .border_color(rgb(0x2c2c2c)),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .flex_none()
                            .gap(px(6.))
                            .child(type_in_btn)
                            .child(delete_wrap),
                    )
                    .into_any_element()
            })
            .collect();

        let add_prompt_btn = Button::new("todo-add-prompt")
            .secondary()
            .size(ComponentSize::Sm)
            .leading_icon(LucideIcon::Plus)
            .label("Add prompt")
            .disabled(!self.todo.loaded || at_limit)
            .on_click(cx.listener(|s, _, w, cx| s.add_todo_prompt(w, cx)));
        let add_prompt_wrap = {
            let wrap = div().relative().child(add_prompt_btn);
            #[cfg(feature = "ui-tests")]
            let wrap = {
                let add_prompt_bounds = self.todo.add_prompt_bounds.clone();
                wrap.child(
                    canvas(
                        move |bounds, _, _| {
                            *add_prompt_bounds.lock().unwrap() = Some(bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
            };
            wrap
        };

        let prompts_section = col()
            .gap(px(10.))
            .child(
                row()
                    .gap(px(6.))
                    .child(
                        lucide_icon(LucideIcon::ClipboardList)
                            .size(px(14.))
                            .text_color(rgb(MUTED)),
                    )
                    .child(
                        text("Pending prompts", 13., TEXT)
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .when(prompt_count > 0, |el| {
                        el.child(
                            div()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(999.))
                                .bg(rgb(0x1f1f1f))
                                .border_1()
                                .border_color(rgb(0x2e2e2e))
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(prompt_count.to_string()),
                        )
                    }),
            )
            .when(prompt_rows.is_empty(), |el| {
                #[allow(unused_mut)]
                let mut empty_box = div()
                    .id("todo-empty-placeholder")
                    .relative()
                    .w_full()
                    .px(px(14.))
                    .py(px(16.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(0x242424))
                    .bg(rgb(0x0f0f0f))
                    .text_size(px(12.5))
                    .text_color(rgb(MUTED))
                    .child("No pending prompts yet. Use “Add prompt” below to queue follow-ups you can type into the terminal later.");
                #[cfg(feature = "ui-tests")]
                {
                    let empty_bounds = self.todo.empty_placeholder_bounds.clone();
                    empty_box = empty_box.child(
                        canvas(
                            move |bounds, _, _| {
                                *empty_bounds.lock().unwrap() = Some(bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    );
                }
                el.child(empty_box)
            })
            .when(!prompt_rows.is_empty(), |el| {
                el.child(col().w_full().gap(px(8.)).children(prompt_rows))
            })
            .child(row().w_full().child(add_prompt_wrap));

        let body = if self.todo.loading && !self.todo.loaded {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(
                    Icon::new(LucideIcon::LoaderCircle)
                        .size(IconSize::Md)
                        .color(rgb(MUTED))
                        .spin(),
                )
                .child(text("Loading session TODO…", 13., MUTED))
                .into_any_element()
        } else {
            div()
                .id("session-todo-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.todo.scroll)
                .px(px(16.))
                .py(px(14.))
                .child(
                    col()
                        .w_full()
                        .gap(px(20.))
                        .child(scratchpad_section)
                        .child(prompts_section),
                )
                .into_any_element()
        };

        Some(
            div()
                .id("session-todo-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x0000005c))
                .flex()
                .flex_row()
                .justify_end()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| s.close_session_todo(w, cx)),
                )
                .child(
                    col()
                        .id("session-todo-drawer")
                        .track_focus(&self.todo.focus)
                        .w(px(680.))
                        .max_w(relative(0.92))
                        .h_full()
                        .bg(rgb(0x131313))
                        .border_l_1()
                        .border_color(rgb(0x282828))
                        .shadow_lg()
                        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                        .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                            if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                                s.close_session_todo(w, cx);
                                w.prevent_default();
                                cx.stop_propagation();
                            }
                        }))
                        .child(header)
                        .children(error_banner)
                        .child(body),
                )
                .into_any_element(),
        )
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod ui_test {
    use super::*;
    use crate::prefs::{Preferences, ShellProfile};

    #[core::prelude::v1::test]
    fn session_todo_ui_and_screenshots() -> anyhow::Result<()> {
        let dir = std::env::var_os("OUTPOST_TODO_SCREENSHOTS").map(std::path::PathBuf::from);
        if let Some(ref d) = dir {
            std::fs::create_dir_all(d)?;
        }

        let mut test = HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(gpui::icons::LucideAssetSource::new()),
            gpui_platform::current_headless_renderer,
        );
        test.update(|cx| {
            cx.set_reduce_motion(true);
            crate::init(cx);
            cx.set_global(crate::hub::Hub {
                bridge: None,
                prefs: Some(Preferences {
                    sound: false,
                    notifications: NotificationLevel::Off,
                    profiles: vec![ShellProfile {
                        id: "sh".into(),
                        name: "Local shell".into(),
                        executable: "/bin/sh".into(),
                        args: vec![],
                    }],
                    ..Default::default()
                }),
                accounts: Value::Null,
                error: String::new(),
            });
        });

        let (bridge, commands) = Bridge::recording();
        let window = test.open_window(size(px(1200.), px(760.)), |w, cx| {
            cx.new(|cx| {
                let mut ws = Workspace::new(false, w, cx);
                ws.bridge = Some(bridge);
                ws.traffic_lights = false;
                ws
            })
        })?;

        let draw = |test: &mut HeadlessAppContext| -> anyhow::Result<()> {
            test.run_until_parked();
            test.update_window(window.into(), |_, w, cx| {
                w.draw(cx).clear(cx);
            })?;
            Ok(())
        };

        let save = |test: &mut HeadlessAppContext, filename: &str| -> anyhow::Result<()> {
            draw(test)?;
            if let Some(ref d) = dir {
                test.capture_screenshot(window.into())?
                    .save(d.join(filename))?;
            }
            Ok(())
        };

        // Open a managed Claude Code session pane with realistic ANSI output.
        let pane_id = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.show(Page::Terminal, w, cx);
                s.event(
                    json!({
                        "event": "opened",
                        "pane": 1,
                        "title": "Billing API refactor · Workstation",
                        "server": "https://outpost.example.com",
                        "tool": "claude",
                        "sessionKey": "sess-billing"
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "connection",
                        "pane": 1,
                        "state": { "kind": "connected" }
                    }),
                    w,
                    cx,
                );
                let id = *s.remote.get(&1).expect("pane 1");
                s.panes[&id].update(cx, |p, cx| {
                    p.reset(110, 36);
                    p.grid_visible = true;
                    let output = concat!(
                        "\x1b[?2004h\x1b[?25l\r\n",
                        "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/projects/billing-api\x1b[0m\r\n",
                        "  \x1b[90m──────────────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                        "  \x1b[1;37m> Refactor webhook retries to use idempotency keys\x1b[0m\r\n\r\n",
                        "  \x1b[32m●\x1b[0m \x1b[1mRead\x1b[0m \x1b[36msrc/billing/webhooks.rs\x1b[0m \x1b[90m(142 lines)\x1b[0m\r\n",
                        "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/billing/webhooks.rs\x1b[0m \x1b[32m+34\x1b[0m \x1b[31m-11\x1b[0m\r\n",
                        "    \x1b[90m48\x1b[0m \x1b[32m+ let key = event.idempotency_key.as_deref().unwrap_or(&event.id);\x1b[0m\r\n",
                        "    \x1b[90m49\x1b[0m \x1b[32m+ if store.seen(key).await? { return Ok(Skipped); }\x1b[0m\r\n\r\n",
                        "  \x1b[34m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mcargo test -p billing-api\x1b[0m\r\n",
                        "    \x1b[32m✔\x1b[0m deduplicates retried invoice.paid events \x1b[90m(18ms)\x1b[0m\r\n",
                        "    \x1b[32m✔\x1b[0m preserves delivery order on burst retries \x1b[90m(24ms)\x1b[0m\r\n\r\n",
                        "  \x1b[1;36m❯\x1b[0m \x1b[90mType a message…\x1b[0m"
                    );
                    p.feed(output.as_bytes(), cx);
                });
                id
            })
        })?;

        // 1. Capture right-click context menu showing "Session TODO…" right below "Write a message…".
        test.update_window(window.into(), |root, _w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.open_context_menu(pane_id, point(px(280.), px(210.)), cx);
            });
        })?;
        save(&mut test, "desktop-context-menu-todo.png")?;

        // Drain setup commands before opening Session TODO.
        while commands.try_recv().is_ok() {}

        // 2. Open Session TODO drawer and populate from server response.
        let load_seq = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.open_session_todo(pane_id, w, cx);
                s.todo.load_seq
            })
        })?;
        let mut requested_todo = false;
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "sessionTodo" && cmd["pane"] == 1 && cmd["seq"] == load_seq {
                requested_todo = true;
            }
        }
        assert!(requested_todo, "opening Session TODO must dispatch sessionTodo");

        let (prompt1_uid, prompt2_uid) = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "sessionTodo",
                        "pane": 1,
                        "seq": load_seq,
                        "scratchpad": "Notes for Billing API refactor:\n- Keep webhook idempotency keys backwards compatible\n- Verify Stripe retry backoff in staging before rollout",
                        "prompts": [
                            {
                                "id": "p-1",
                                "text": "Run cargo test -p billing-api and summarize any failing webhook cases"
                            },
                            {
                                "id": "p-2",
                                "text": "Audit the invoice retry handler:\n1. Check idempotency key collision handling\n2. Ensure 429 responses honor Retry-After\n3. Add a regression test for duplicate callbacks"
                            },
                            {
                                "id": "p-3",
                                "text": "Draft release notes for v1.4 webhook changes"
                            }
                        ],
                        "updatedAt": "2026-12-10T10:00:00Z"
                    }),
                    w,
                    cx,
                );
                assert!(s.todo.open);
                assert!(s.todo.loaded);
                assert_eq!(s.todo.prompts.len(), 3);
                // Multi-line prompt auto-grows taller than single-line prompt.
                assert_eq!(s.todo.prompts[0].input.read(cx).effective_rows(), 1);
                assert!(s.todo.prompts[1].input.read(cx).effective_rows() >= 4);
                (s.todo.prompts[0].uid, s.todo.prompts[1].uid)
            })
        })?;

        save(&mut test, "desktop-todo-drawer.png")?;

        // 3. Click the real "Delete" button on prompt 2 to open GPUI's native Popconfirm.
        let delete_center = test.update_window(window.into(), |root, _w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            ws.todo
                .delete_bounds
                .lock()
                .unwrap()
                .get(&prompt2_uid)
                .copied()
                .expect("prompt 2 delete bounds")
                .center()
        })?;
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: delete_center,
                    pressed_button: None,
                    modifiers: Default::default(),
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: delete_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: delete_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })?;
        save(&mut test, "desktop-todo-popconfirm.png")?;

        // Pressing Escape while Popconfirm is open dismisses ONLY the Popconfirm, keeping the drawer open.
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse("escape").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, _w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(ws.todo.open, "Escape on Popconfirm must not close the Session TODO drawer");
            assert_eq!(ws.todo.prompts.len(), 3);
        })?;

        // Re-open Popconfirm and press Enter to confirm deletion.
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: delete_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: delete_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse("enter").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, _w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            assert_eq!(ws.todo.prompts.len(), 2, "confirming Delete must remove the prompt");
        })?;
        let mut saw_save = false;
        let mut first_save_seq = None;
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "saveSessionTodo" && cmd["input"]["prompts"].as_array().unwrap().len() == 2 {
                saw_save = true;
                first_save_seq = cmd["seq"].as_u64();
            }
        }
        assert!(saw_save, "deleting a prompt must save updated TODO to server");
        let first_save_seq = first_save_seq.expect("save seq");

        // Single-flight serialization: editing & flushing while first save is in flight must queue,
        // not emit a concurrent second saveSessionTodo until sessionTodoSaved acknowledges the first.
        test.update_window(window.into(), |root, _w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.todo
                    .scratchpad
                    .update(cx, |sp, cx| sp.set_value("Updated while saving", cx));
            });
        })?;
        test.run_until_parked();
        test.update_window(window.into(), |root, _w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                assert!(s.todo.max_wait_gen.is_some(), "edit must arm max-wait timer");
                s.flush_session_todo(cx);
                assert!(s.todo.pending_save.contains_key(&pane_id));
            });
        })?;
        while let Ok(cmd) = commands.try_recv() {
            assert_ne!(
                cmd["op"], "saveSessionTodo",
                "must not overlap two saveSessionTodo commands for the same pane"
            );
        }
        // Completing the first in-flight save immediately flushes the queued latest snapshot.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "sessionTodoSaved",
                        "pane": 1,
                        "seq": first_save_seq,
                    }),
                    w,
                    cx,
                );
            });
        })?;
        let mut flushed_queued = false;
        let mut second_save_seq = None;
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "saveSessionTodo"
                && cmd["input"]["scratchpad"] == "Updated while saving"
            {
                flushed_queued = true;
                second_save_seq = cmd["seq"].as_u64();
            }
        }
        assert!(flushed_queued, "queued save must flush once in-flight save settles");
        if let Some(seq) = second_save_seq {
            test.update_window(window.into(), |root, w, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.event(json!({ "event": "sessionTodoSaved", "pane": 1, "seq": seq }), w, cx);
                    assert!(!s.todo.saving);
                    assert!(s.todo.saved_once);
                });
            })?;
        }

        // 4. "Type In" writes prompt 1 via bracketed paste (without auto-Enter) and closes drawer.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.type_in_todo_prompt(prompt1_uid, w, cx);
                assert!(!s.todo.open, "Type In must close the Session TODO drawer");
            });
        })?;
        let mut typed = Vec::new();
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "input"
                && let Some(b64) = cmd["data"].as_str()
                && let Ok(bytes) = STANDARD.decode(b64)
            {
                typed.extend_from_slice(&bytes);
            }
        }
        let typed_str = String::from_utf8_lossy(&typed);
        assert_eq!(
            typed_str,
            "\x1b[200~Run cargo test -p billing-api and summarize any failing webhook cases\x1b[201~"
        );

        // 5. Keyboard shortcut (Cmd+Shift+L on macOS, Ctrl+Shift+L elsewhere) toggles the drawer:
        // opens it when closed, and when open (even while editing scratchpad) flushes & closes it.
        while commands.try_recv().is_ok() {}
        let todo_key = if cfg!(target_os = "macos") {
            "cmd-shift-l"
        } else {
            "ctrl-shift-l"
        };
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse(todo_key).unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        let reopen_seq = test.update_window(window.into(), |root, _w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(ws.todo.open, "Session TODO shortcut must open the drawer");
            ws.todo.load_seq
        })?;
        // Complete the load, focus & edit scratchpad, then press shortcut again to flush & close.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "sessionTodo",
                        "pane": 1,
                        "seq": reopen_seq,
                        "scratchpad": "Before shortcut close",
                        "prompts": [],
                        "updatedAt": "2026-12-10T10:05:00Z"
                    }),
                    w,
                    cx,
                );
                let focus = s.todo.scratchpad.read(cx).focus_handle(cx);
                focus.focus(w, cx);
                s.todo
                    .scratchpad
                    .update(cx, |sp, cx| sp.set_value("Saved on shortcut toggle", cx));
            });
        })?;
        draw(&mut test)?;
        while commands.try_recv().is_ok() {}
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse(todo_key).unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(!ws.todo.open, "Session TODO shortcut must close the drawer");
            assert!(
                ws.panes[&pane_id].read(cx).focus.is_focused(w),
                "closing Session TODO via shortcut must restore terminal focus"
            );
        })?;
        let mut flushed_on_toggle = false;
        while let Ok(cmd) = commands.try_recv() {
            if cmd["op"] == "saveSessionTodo"
                && cmd["input"]["scratchpad"] == "Saved on shortcut toggle"
            {
                flushed_on_toggle = true;
            }
        }
        assert!(
            flushed_on_toggle,
            "closing Session TODO via shortcut must flush pending unsaved edits"
        );

        // 6. The empty Pending prompts placeholder is non-interactive, and "Add prompt" sits
        // below it so users can click it consecutively at the bottom while adding prompts.
        let empty_open_seq = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.open_session_todo(pane_id, w, cx);
                s.todo.load_seq
            })
        })?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "sessionTodo",
                        "pane": 1,
                        "seq": empty_open_seq,
                        "scratchpad": "",
                        "prompts": [],
                        "updatedAt": null
                    }),
                    w,
                    cx,
                );
                assert!(s.todo.prompts.is_empty());
            });
        })?;
        draw(&mut test)?;
        if let Some(ref d) = dir {
            test.capture_screenshot(window.into())?
                .save(d.join("todo-empty-bottom-add.png"))?;
        }
        let (empty_bounds, add_bounds) = test.update_window(window.into(), |root, _w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            (
                ws.todo
                    .empty_placeholder_bounds
                    .lock()
                    .unwrap()
                    .expect("empty placeholder bounds"),
                ws.todo
                    .add_prompt_bounds
                    .lock()
                    .unwrap()
                    .expect("add prompt button bounds"),
            )
        })?;
        assert!(
            add_bounds.origin.y >= empty_bounds.bottom(),
            "Add prompt button must sit below the empty placeholder"
        );
        let empty_center = empty_bounds.center();
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: empty_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: empty_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, _w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(
                ws.todo.prompts.is_empty(),
                "clicking the non-interactive empty placeholder must not add a prompt"
            );
        })?;

        let add_center = add_bounds.center();
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: add_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: add_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            assert_eq!(
                ws.todo.prompts.len(),
                1,
                "clicking the bottom Add prompt button must add a prompt"
            );
            assert!(
                ws.todo.prompts[0].input.read(cx).focus_handle(cx).is_focused(w),
                "newly added prompt input must receive focus"
            );
        })?;
        Ok(())
    }

    #[core::prelude::v1::test]
    fn pending_prompts_badges_and_screenshots() -> anyhow::Result<()> {
        let dir =
            std::env::var_os("OUTPOST_PENDING_BADGE_SCREENSHOTS").map(std::path::PathBuf::from);
        if let Some(ref d) = dir {
            std::fs::create_dir_all(d)?;
        }

        let mut test = HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(gpui::icons::LucideAssetSource::new()),
            gpui_platform::current_headless_renderer,
        );
        test.update(|cx| {
            cx.set_reduce_motion(true);
            crate::init(cx);
            cx.set_global(crate::hub::Hub {
                bridge: None,
                prefs: Some(Preferences {
                    sound: false,
                    notifications: NotificationLevel::Off,
                    profiles: vec![ShellProfile {
                        id: "sh".into(),
                        name: "Local shell".into(),
                        executable: "/bin/sh".into(),
                        args: vec![],
                    }],
                    ..Default::default()
                }),
                accounts: Value::Null,
                error: String::new(),
            });
        });

        let (bridge, commands) = Bridge::recording();
        let window = test.open_window(size(px(1240.), px(720.)), |w, cx| {
            cx.new(|cx| {
                let mut ws = Workspace::new(false, w, cx);
                ws.bridge = Some(bridge);
                ws.traffic_lights = false;
                ws
            })
        })?;

        let draw = |test: &mut HeadlessAppContext| -> anyhow::Result<()> {
            test.run_until_parked();
            test.update_window(window.into(), |_, w, cx| {
                w.draw(cx).clear(cx);
            })?;
            Ok(())
        };

        let save = |test: &mut HeadlessAppContext, filename: &str| -> anyhow::Result<()> {
            draw(test)?;
            if let Some(ref d) = dir {
                test.capture_screenshot(window.into())?
                    .save(d.join(filename))?;
            }
            Ok(())
        };

        // Tab 1: split view — left pane has 3 pending prompts, right pane has 0 (no badge).
        // Tab 2: single pane with 1 pending prompt.
        // Tab 3: single pane with 0 pending prompts (completely untouched).
        let (pane1, pane2, tab1_id, tab2_id) = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.show(Page::Terminal, w, cx);
                s.event(
                    json!({
                        "event": "opened",
                        "pane": 1,
                        "title": "Billing API refactor · Workstation",
                        "server": "https://outpost.example.com",
                        "tool": "claude",
                        "sessionKey": "sess-billing",
                        "pendingPrompts": 3
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "connection",
                        "pane": 1,
                        "state": { "kind": "connected" }
                    }),
                    w,
                    cx,
                );
                let p1 = *s.remote.get(&1).expect("pane 1");
                s.split_at = Some((p1, Axis::Across));
                s.event(
                    json!({
                        "event": "opened",
                        "pane": 2,
                        "title": "Search indexer · Workstation",
                        "server": "https://outpost.example.com",
                        "tool": "codex",
                        "sessionKey": "sess-search"
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "connection",
                        "pane": 2,
                        "state": { "kind": "connected" }
                    }),
                    w,
                    cx,
                );
                let p2 = *s.remote.get(&2).expect("pane 2");
                let tab1_id = s.tabs[0].id;

                s.event(
                    json!({
                        "event": "opened",
                        "pane": 3,
                        "title": "Docs polish · Workstation",
                        "server": "https://outpost.example.com",
                        "tool": "kimi",
                        "sessionKey": "sess-docs",
                        "pendingPrompts": 1
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "connection",
                        "pane": 3,
                        "state": { "kind": "connected" }
                    }),
                    w,
                    cx,
                );
                let tab2_id = s.tabs[1].id;

                s.event(
                    json!({
                        "event": "opened",
                        "pane": 4,
                        "title": "Release scripts · Workstation",
                        "server": "https://outpost.example.com",
                        "tool": "codex",
                        "sessionKey": "sess-release"
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "connection",
                        "pane": 4,
                        "state": { "kind": "connected" }
                    }),
                    w,
                    cx,
                );

                // Populate realistic terminal content in Tab 1's split panes and focus Tab 1 / Pane 1.
                s.panes[&p1].update(cx, |p, cx| {
                    p.reset(74, 34);
                    p.grid_visible = true;
                    let out = concat!(
                        "\x1b[?25l\r\n",
                        "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90m~/projects/billing-api\x1b[0m\r\n",
                        "  \x1b[90m──────────────────────────────────────────────\x1b[0m\r\n\r\n",
                        "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/billing/webhooks.rs\x1b[0m \x1b[32m+34\x1b[0m \x1b[31m-11\x1b[0m\r\n",
                        "  \x1b[34m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mcargo test -p billing-api\x1b[0m\r\n",
                        "    \x1b[32m✔\x1b[0m deduplicates retried invoice.paid events\r\n\r\n",
                        "  \x1b[1;36m❯\x1b[0m \x1b[90mType a message…\x1b[0m"
                    );
                    p.feed(out.as_bytes(), cx);
                });
                s.panes[&p2].update(cx, |p, cx| {
                    p.reset(74, 34);
                    p.grid_visible = true;
                    let out = concat!(
                        "\x1b[?25l\r\n",
                        "  \x1b[1;37mCodex\x1b[0m \x1b[90m~/projects/search-indexer\x1b[0m\r\n",
                        "  \x1b[90m──────────────────────────────────────────────\x1b[0m\r\n\r\n",
                        "  \x1b[32m✔\x1b[0m Indexed 42,180 documents in 1.4s\r\n",
                        "  \x1b[90mNo pending prompts — header stays completely unchanged.\x1b[0m\r\n\r\n",
                        "  \x1b[1;37m›\x1b[0m \x1b[90mAsk Codex…\x1b[0m"
                    );
                    p.feed(out.as_bytes(), cx);
                });
                s.select(p1, w, cx);
                assert_eq!(s.panes[&p1].read(cx).pending_prompts, 3);
                assert_eq!(s.panes[&p2].read(cx).pending_prompts, 0);
                (p1, p2, tab1_id, tab2_id)
            })
        })?;

        draw(&mut test)?;
        // Verify badges recorded ONLY for sessions with pending_prompts > 0.
        let (pane1_center, tab1_center, tab2_center) =
            test.update_window(window.into(), |root, _w, cx| {
                let ws = root.downcast::<Workspace>().unwrap().read(cx);
                let bounds = ws.todo.badge_bounds.lock().unwrap();
                assert!(
                    bounds.contains_key(&format!("pane:{pane1}")),
                    "pane 1 with 3 pending prompts must render badge"
                );
                assert!(
                    !bounds.contains_key(&format!("pane:{pane2}")),
                    "pane 2 with 0 pending prompts must NOT render badge"
                );
                assert!(
                    bounds.contains_key(&format!("tab:{tab1_id}")),
                    "tab 1 with 3 pending prompts must render badge"
                );
                assert!(
                    bounds.contains_key(&format!("tab:{tab2_id}")),
                    "tab 2 with 1 pending prompt must render badge"
                );
                (
                    bounds[&format!("pane:{pane1}")].center(),
                    bounds[&format!("tab:{tab1_id}")].center(),
                    bounds[&format!("tab:{tab2_id}")].center(),
                )
            })?;

        // 1. Clean overview of tabs + split pane headers (no tooltip yet).
        save(&mut test, "desktop-pending-badges.png")?;

        // 2. Hover the pane header badge next to "Billing API refactor · Workstation" and advance virtual clock for tooltip.
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pane1_center,
                    pressed_button: None,
                    modifiers: Default::default(),
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.advance_clock(Duration::from_millis(500));
        save(&mut test, "desktop-pane-badge-tooltip.png")?;

        // 3. Hover the inactive Tab 2 area (left of close button) and advance virtual clock for unified tab tooltip.
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: tab2_center,
                    pressed_button: None,
                    modifiers: Default::default(),
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.advance_clock(Duration::from_millis(700));
        save(&mut test, "desktop-tab-badge-tooltip.png")?;

        // 4. Clicking the pane header badge directly opens Session TODO for pane 1.
        while commands.try_recv().is_ok() {}
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pane1_center,
                    pressed_button: None,
                    modifiers: Default::default(),
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: pane1_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: pane1_center,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                assert!(s.todo.open, "clicking pane header badge must open Session TODO");
                assert_eq!(s.todo.pane, Some(pane1));
                s.close_session_todo(w, cx);
            });
        })?;

        // 5. Syncing catalogue update with pendingPrompts = 0 removes the badge cleanly.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.todo.badge_bounds.lock().unwrap().clear();
                s.event(
                    json!({
                        "event": "accounts",
                        "accounts": [],
                        "sessions": [
                            { "id": "sess-billing", "pendingPrompts": 0 }
                        ],
                        "recent": []
                    }),
                    w,
                    cx,
                );
                assert_eq!(s.panes[&pane1].read(cx).pending_prompts, 0);
            });
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, _w, cx| {
            let ws = root.downcast::<Workspace>().unwrap().read(cx);
            let bounds = ws.todo.badge_bounds.lock().unwrap();
            assert!(
                !bounds.contains_key(&format!("pane:{pane1}")),
                "clearing pending prompts to 0 must remove pane badge"
            );
            assert!(
                !bounds.contains_key(&format!("tab:{tab1_id}")),
                "clearing pending prompts to 0 must remove tab badge"
            );
        })?;

        // A background split tab targets its last active pane, even with no pending prompts.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.select(pane2, w, cx);
                s.select(s.tabs[1].active, w, cx);
            });
            w.draw(cx).clear(cx);
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: tab1_center,
                    button: MouseButton::Right,
                    ..Default::default()
                }),
                cx,
            );
        })?;
        save(&mut test, "desktop-tab-context-menu-todo.png")?;
        test.update_window(window.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            assert_eq!(ws.read(cx).current, 1);
            // Skip Rename tab and choose Session TODO.
            for key in ["down", "down", "enter"] {
                let keystroke = Keystroke::parse(key).unwrap();
                w.dispatch_keystroke(keystroke.clone(), cx);
                w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
            }
            let s = ws.read(cx);
            assert!(s.overlay.is_none());
            assert!(s.todo.open);
            assert_eq!(s.current, 0);
            assert_eq!(s.todo.pane, Some(pane2));
        })?;
        Ok(())
    }
}

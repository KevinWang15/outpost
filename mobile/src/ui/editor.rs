//! A single system editor follows the active GPUI field. Reflow only moves
//! the control. Replacing its text would discard the IME, selection and undo.
use super::*;
use std::sync::Mutex;

// A signal carries no text. In particular an old Android Activity can never
// deliver its last edit to the next field or to a replacement Activity.
static CHANGES: Mutex<Option<async_channel::Sender<()>>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum EditorKind {
    Draft = 0,
    Address = 1,
    Search = 2,
    Find = 3,
    Text = 4,
    Secret = 5,
    Multiline = 6,
}

pub struct Layout<'a> {
    pub bounds: Bounds<Pixels>,
    pub clip: Bounds<Pixels>,
    pub initial: Option<&'a str>,
    pub hint: &'static str,
    pub kind: EditorKind,
    pub focused: bool,
}

pub struct Snapshot {
    pub text: String,
    pub marked: bool,
    pub lines: usize,
    pub focused: bool,
    pub submitted: bool,
}

pub struct NativeEditor {
    pub layout: fn(Layout),
    pub read: fn() -> Option<Snapshot>,
    pub paste: fn(),
    pub insert: fn(&str),
    pub hide: fn(),
}

impl NativeEditor {
    pub extern "C" fn changed() {
        if let Ok(sender) = CHANGES.lock()
            && let Some(tx) = sender.as_ref()
        {
            let _ = tx.try_send(());
        }
    }
}

pub(super) enum Model {
    Line(Entity<InputState>),
    Block(Entity<TextBoxState>),
}

impl Model {
    pub(super) fn focus(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Line(f) => f.read(cx).focus_handle(cx),
            Self::Block(f) => f.read(cx).focus_handle(cx),
        }
    }

    pub(super) fn value<'a>(&self, cx: &'a App) -> &'a str {
        match self {
            Self::Line(f) => f.read(cx).value(),
            Self::Block(f) => f.read(cx).value(),
        }
    }

    fn update(&self, value: &str, cx: &mut App) {
        match self {
            Self::Line(f) => f.update(cx, |f, cx| f.set_value(value, cx)),
            Self::Block(f) => f.update(cx, |f, cx| f.set_value(value, cx)),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Geometry {
    bounds: Bounds<Pixels>,
    clip: Bounds<Pixels>,
}

pub(super) struct Slot {
    pub model: Model,
    pub kind: EditorKind,
    pub hint: &'static str,
}

struct Mounted {
    slot: Slot,
    geometry: Geometry,
    focused: bool,
    // Last value sent to or received from this control. A change from Rust
    // (clear, a directory suggestion, Paste server address) must win a race
    // with a queued native notification.
    value: String,
}

#[derive(Default)]
pub(super) struct Editor {
    pub native: Option<NativeEditor>,
    next: Option<(Slot, Geometry)>,
    mounted: Option<Mounted>,
    lines: usize,
    pub marked: bool,
}

impl Editor {
    fn hide(&mut self) {
        if self.mounted.take().is_some()
            && let Some(native) = &self.native
        {
            (native.hide)();
        }
        self.lines = 1;
        self.marked = false;
    }

    fn layout(&mut self, w: &Window, cx: &App) {
        let Some((slot, geometry)) = self.next.take() else {
            self.hide();
            return;
        };
        let focus = slot.model.focus(cx);
        let focused = slot.kind == EditorKind::Draft || focus.is_focused(w);
        let value = slot.model.value(cx);
        let initial = if let Some(current) = &mut self.mounted
            && current.slot.kind == slot.kind
            && current.slot.model.focus(cx) == focus
            && current.value == value
        {
            if current.geometry == geometry && current.focused == focused {
                return;
            }
            current.geometry = geometry;
            current.focused = focused;
            None
        } else {
            self.hide();
            Some(value)
        };
        if let Some(native) = &self.native {
            (native.layout)(Layout {
                bounds: geometry.bounds,
                clip: geometry.clip,
                initial,
                kind: slot.kind,
                hint: slot.hint,
                focused,
            });
            if initial.is_some() {
                self.mounted = Some(Mounted {
                    slot,
                    geometry,
                    focused,
                    value: value.to_owned(),
                });
            }
        }
    }
}

impl Phone {
    pub fn with_editor(
        mut self,
        editor: NativeEditor,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        self.editor.native = Some(editor);
        let (tx, changes) = async_channel::bounded(1);
        *CHANGES.lock().unwrap() = Some(tx);
        cx.spawn_in(window, async move |this, cx| {
            while changes.recv().await.is_ok() {
                if this
                    .update_in(cx, |s, w, cx| s.editor_changed(w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.on_release(|s, _| s.editor.hide()).detach();
        self
    }

    fn editor_changed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = &mut self.editor.mounted else {
            return;
        };
        if current.slot.kind == EditorKind::Draft {
            self.read_editor(cx);
            return;
        }
        let Some(snapshot) = self.editor.native.as_ref().and_then(|n| (n.read)()) else {
            return;
        };
        let model = &current.slot.model;
        if current.value != model.value(cx) {
            return;
        }
        let focus = model.focus(cx);
        if current.focused != snapshot.focused {
            current.focused = snapshot.focused;
            if snapshot.focused {
                focus.focus(w, cx);
            } else if focus.is_focused(w) {
                self.focus.focus(w, cx);
            }
            cx.notify();
        }
        // Never commit a candidate to a filter, a profile or a session.
        self.editor.marked = snapshot.marked;
        if snapshot.marked {
            return;
        }
        if snapshot.text != current.value {
            current.value = snapshot.text;
            model.update(&current.value, cx);
            cx.notify();
        }
        if snapshot.submitted {
            match (current.slot.kind, self.page) {
                (EditorKind::Address, Page::Welcome) => self.connect(w, cx),
                (EditorKind::Search, Page::History) => self.submit_history(w, cx),
                _ => self.dismiss_keyboard(w, cx),
            }
        }
    }

    pub(super) fn read_editor(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(native) = &self.editor.native else {
            return true;
        };
        let Some(current) = &mut self.editor.mounted else {
            return false;
        };
        if current.slot.kind != EditorKind::Draft
            || current.slot.model.focus(cx) != self.draft.read(cx).focus_handle(cx)
            || current.value != self.draft.read(cx).value()
        {
            return false;
        }
        let Some(draft) = (native.read)() else {
            return false;
        };
        let lines = draft.lines.clamp(1, 3);
        let was_marked = self.editor.marked;
        if was_marked != draft.marked || self.editor.lines != lines {
            self.editor.marked = draft.marked;
            self.editor.lines = lines;
            cx.notify();
        }
        let changed = self.draft.read(cx).value() != draft.text;
        if changed {
            current.value = draft.text;
            self.draft
                .update(cx, |edit, cx| edit.set_value_silent(&current.value, cx));
            self.sync_draft(cx);
            cx.notify();
        }
        if !draft.marked && (changed || was_marked) {
            self.queue_recent(cx);
        }
        !self.editor.marked
    }

    pub(super) fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.dictation.cancel();
        self.read_editor(cx);
        self.editor.hide();
    }

    pub(super) fn native_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let height =
            ComponentSize::Xl.height() + px(20.) * self.editor.lines.saturating_sub(1) as f32;
        let slot = Slot {
            model: Model::Block(self.draft.clone()),
            kind: EditorKind::Draft,
            hint: Self::placeholder(self.page == Page::Terminal),
        };
        slot.surface(cx.entity()).w_full().h(height)
    }

    // The final canvas runs after the page's fields have been painted. A
    // removed field, including a conditional form row, leaves no overlay behind.
    pub(super) fn finish_editor(&self, cx: &Context<Self>) -> impl IntoElement {
        let owner = cx.entity();
        canvas(
            |_, _, _| (),
            move |_, _, w, cx| {
                owner.update(cx, |s, cx| s.editor.layout(w, cx));
            },
        )
        .absolute()
        .inset_0()
    }
}

impl Slot {
    pub(super) fn surface(self, owner: Entity<Phone>) -> impl IntoElement + Styled {
        canvas(
            |_, _, _| (),
            move |bounds, _, w, cx| {
                // An offscreen row is still editing. Dismounting on a zero clip
                // drops composition and repeatedly opens and closes the keyboard.
                let mut clip = bounds.intersect(&w.content_mask().bounds);
                if clip.is_empty() {
                    clip = Bounds::new(bounds.origin, Size::default());
                }
                owner.update(cx, |s, _| {
                    s.editor.next = Some((self, Geometry { bounds, clip }));
                });
            },
        )
    }
}

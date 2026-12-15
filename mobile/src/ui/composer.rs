//! Native text controls own selection, marked text, undo and the edit menu.
//! GPUI owns layout and the session draft. Only seed the control on mount:
//! writing text back during a resize would reset the selection and IME.
use super::*;
use std::sync::Mutex;

// Each app hosts a single native editor. Rebind the sender when Android
// recreates its Activity. Never send text through an asynchronous callback.
static CHANGES: Mutex<Option<async_channel::Sender<()>>> = Mutex::new(None);

impl Composer {
    pub extern "C" fn changed() {
        if let Ok(sender) = CHANGES.lock()
            && let Some(tx) = sender.as_ref()
        {
            let _ = tx.try_send(());
        }
    }
}

pub struct Draft {
    pub text: String,
    pub marked: bool,
    pub lines: usize,
}

pub struct Composer {
    pub layout: fn(Bounds<Pixels>, Option<&str>, &str),
    pub read: fn() -> Option<Draft>,
    pub paste: fn(),
    pub insert: fn(&str),
    pub hide: fn(),
}

#[derive(Default)]
pub(super) struct Editor {
    pub native: Option<Composer>,
    bounds: Option<Bounds<Pixels>>,
    lines: usize,
    pub marked: bool,
}

impl Phone {
    pub fn with_composer(mut self, composer: Composer, cx: &mut Context<Self>) -> Self {
        self.editor.native = Some(composer);
        let (tx, changes) = async_channel::bounded(1);
        *CHANGES.lock().unwrap() = Some(tx);
        // Notifications are coalesced. Always read the current control, so an
        // old keyboard event can't deliver text to a different conversation.
        cx.spawn(async move |this, cx| {
            while changes.recv().await.is_ok() {
                if this.update(cx, |s, cx| s.read_editor(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        self
    }

    pub(super) fn read_editor(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(native) = &self.editor.native else {
            return true;
        };
        if self.editor.bounds.is_none() {
            return false;
        }
        let Some(draft) = (native.read)() else {
            return false;
        };
        let lines = draft.lines.clamp(1, 3);
        if self.editor.marked != draft.marked || self.editor.lines != lines {
            self.editor.marked = draft.marked;
            self.editor.lines = lines;
            cx.notify();
        }
        if self.draft.read(cx).value() != draft.text {
            self.draft
                .update(cx, |edit, cx| edit.set_value_silent(draft.text, cx));
            self.sync_draft(cx);
            cx.notify();
        }
        !self.editor.marked
    }

    pub(super) fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.dictation.cancel();
        if self.editor.bounds.is_some() {
            self.read_editor(cx);
            self.editor.bounds = None;
            self.editor.lines = 1;
            self.editor.marked = false;
            if let Some(native) = &self.editor.native {
                (native.hide)();
            }
        }
    }

    pub(super) fn native_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let height =
            ComponentSize::Xl.height() + px(20.) * self.editor.lines.saturating_sub(1) as f32;
        canvas(
            |_, _, _| (),
            move |bounds, _, _, cx| {
                view.update(cx, |s, cx| {
                    if s.tool != Tool::Compose || s.editor.bounds == Some(bounds) {
                        return;
                    }
                    let Some(native) = &s.editor.native else {
                        return;
                    };
                    let initial = s
                        .editor
                        .bounds
                        .replace(bounds)
                        .is_none()
                        .then(|| s.draft.read(cx).value());
                    (native.layout)(bounds, initial, Self::placeholder(s.page == Page::Terminal));
                });
            },
        )
        .w_full()
        .h(height)
    }
}

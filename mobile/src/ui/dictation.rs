//! Recognition is scoped to one mounted Compose editor. Only the final
//! transcript becomes an edit. Neither audio nor partial results enter Live.
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicI64, Ordering},
};

pub(super) const PREVIEW_HEIGHT: f32 = 44.;

pub enum SpeechCommand {
    /// BCP 47 language tag, or the device language when empty.
    Start(&'static str),
    Finish,
    Cancel,
}

/// A backend owns audio capture and reports events tagged with the request ID.
/// Finish asks for one final transcript. Cancel discards the entire attempt.
type SpeechBackend = Box<dyn FnMut(i64, SpeechCommand)>;

pub enum SpeechEvent {
    Listening,
    Partial(String),
    Finishing,
    Final(String),
    Failed(String),
    Cancelled,
}

// Only the OS bridge needs a process-wide callback. Each app has one native
// editor and Android can recreate its Activity while callbacks are in flight.
static NATIVE_EVENTS: Mutex<Option<async_channel::Sender<(i64, SpeechEvent)>>> = Mutex::new(None);
static NEXT_ID: AtomicI64 = AtomicI64::new(1);

impl SpeechEvent {
    pub fn publish_native(self, id: i64) {
        if let Ok(events) = NATIVE_EVENTS.lock()
            && let Some(tx) = events.as_ref()
        {
            let _ = tx.try_send((id, self));
        }
    }

    pub fn native(id: i64, event: &str, text: String) {
        let event = match event {
            "listening" => Self::Listening,
            "partial" => Self::Partial(text),
            "finishing" => Self::Finishing,
            "final" => Self::Final(text),
            "cancelled" => Self::Cancelled,
            "error" => Self::Failed(text),
            _ => Self::Failed("Dictation stopped. Try again.".into()),
        };
        event.publish_native(id);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Listening,
    Finishing,
}

struct Attempt {
    id: i64,
    phase: Phase,
    preview: String,
}

#[derive(Default)]
pub(super) struct Dictation {
    pub backend: Option<SpeechBackend>,
    active: Option<Attempt>,
}

impl Dictation {
    pub fn busy(&self) -> bool {
        self.active.is_some()
    }

    fn start(&mut self, language: &'static str) {
        let Some(backend) = self.backend.as_mut() else {
            return;
        };
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        self.active = Some(Attempt {
            id,
            phase: Phase::Starting,
            preview: String::new(),
        });
        backend(id, SpeechCommand::Start(language));
    }

    pub fn cancel(&mut self) {
        if let Some(active) = self.active.take()
            && let Some(backend) = self.backend.as_mut()
        {
            backend(active.id, SpeechCommand::Cancel);
        }
    }

    fn update(&mut self, id: i64, event: SpeechEvent) -> Result<Option<String>, String> {
        let Some(active) = self.active.as_mut().filter(|a| a.id == id) else {
            return Ok(None);
        };
        match event {
            SpeechEvent::Listening if active.phase == Phase::Starting => {
                active.phase = Phase::Listening
            }
            SpeechEvent::Listening => {}
            SpeechEvent::Partial(text) => {
                if active.phase == Phase::Starting {
                    active.phase = Phase::Listening;
                }
                active.preview = text;
            }
            SpeechEvent::Finishing => active.phase = Phase::Finishing,
            SpeechEvent::Cancelled => self.active = None,
            SpeechEvent::Failed(error) => {
                self.active = None;
                return Err(error);
            }
            SpeechEvent::Final(text) => {
                self.active = None;
                if text.trim().is_empty() {
                    return Err("No speech detected. Try again.".into());
                }
                return Ok(Some(text));
            }
        }
        Ok(None)
    }
}

impl Phone {
    pub fn with_native_dictation(
        self,
        command: fn(i64, SpeechCommand),
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, events) = async_channel::unbounded();
        *NATIVE_EVENTS.lock().unwrap() = Some(tx);
        self.with_dictation(command, events, w, cx)
    }

    /// The backend owns its event stream. A result belongs to the editor
    /// that started the request, even when another window is opened.
    pub fn with_dictation(
        mut self,
        backend: impl FnMut(i64, SpeechCommand) + 'static,
        events: async_channel::Receiver<(i64, SpeechEvent)>,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        self.dictation.backend = Some(Box::new(backend));
        cx.on_release(|s, _| s.dictation.cancel()).detach();
        cx.spawn_in(w, async move |this, cx| {
            while let Ok((id, event)) = events.recv().await {
                if this
                    .update_in(cx, |s, w, cx| s.speech_event(id, event, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        self
    }

    fn speech_event(
        &mut self,
        id: i64,
        event: SpeechEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, SpeechEvent::Finishing)
            && self
                .dictation
                .active
                .as_ref()
                .is_some_and(|a| a.id == id && a.phase != Phase::Finishing)
        {
            self.wait_for_final(id, cx);
        }
        match self.dictation.update(id, event) {
            Ok(Some(text)) => {
                if !self.read_editor(cx) {
                    self.notice = Some("Finish the current keyboard edit before dictating.".into());
                } else if let Some(native) = &self.editor.native {
                    (native.insert)(&text);
                } else {
                    self.draft.update(cx, |edit, cx| {
                        edit.replace_text_in_range(None, &text, w, cx)
                    });
                }
            }
            Err(error) => self.notice = Some(error),
            Ok(None) => {}
        }
        cx.notify();
    }

    // A recognizer can stop capturing audio without ever delivering a final
    // result. Never promote a provisional transcript or leave Send disabled.
    fn wait_for_final(&self, id: i64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(10))
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.dictation.active.as_ref().is_some_and(|a| a.id == id) {
                    s.dictation.cancel();
                    s.notice = Some("Dictation timed out. Try again.".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_dictation(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = &mut self.dictation.active {
            if active.phase == Phase::Listening
                && let Some(backend) = self.dictation.backend.as_mut()
            {
                let id = active.id;
                active.phase = Phase::Finishing;
                backend(id, SpeechCommand::Finish);
                self.wait_for_final(id, cx);
            }
        } else if self.read_editor(cx) {
            self.notice = None;
            self.dictation.start(self.preferences.language);
        } else {
            self.notice = Some("Finish the current keyboard edit before dictating.".into());
        }
        cx.notify();
    }

    pub(super) fn microphone(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let phase = self.dictation.active.as_ref().map(|a| a.phase);
        let listening = phase == Some(Phase::Listening);
        let waiting = matches!(phase, Some(Phase::Starting | Phase::Finishing));
        div()
            .id("dictate")
            .aria_label(match phase {
                None => "Dictate into draft",
                Some(Phase::Starting) => "Starting dictation",
                Some(Phase::Listening) => "Stop dictation",
                Some(Phase::Finishing) => "Finishing dictation",
            })
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(44.))
            .rounded_full()
            .when(!waiting, |d| {
                d.cursor_pointer()
                    .active(|s| s.bg(rgb(STROKE)))
                    .on_click(cx.listener(|s, _, _, cx| s.toggle_dictation(cx)))
            })
            .when(listening, |d| {
                d.bg(rgb(TEXT))
                    .child(div().size(px(16.)).rounded(px(4.)).bg(rgb(BLACK)))
            })
            .when(!listening, |d| {
                d.child(
                    lucide_icon(if waiting {
                        LucideIcon::Clock
                    } else {
                        LucideIcon::Mic
                    })
                    .size(px(21.))
                    .color(rgb(if waiting { MUTED } else { TEXT })),
                )
            })
    }

    pub(super) fn speech_preview(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let active = self.dictation.active.as_ref()?;
        let label = match active.phase {
            Phase::Starting => "Starting…",
            Phase::Listening => "Listening…",
            Phase::Finishing => "Finishing…",
        };
        let text = if active.preview.is_empty() {
            label.to_owned()
        } else {
            active.preview.clone()
        };
        Some(
            div()
                .h(px(PREVIEW_HEIGHT))
                .flex_shrink_0()
                .bg(rgb(BORDER))
                .flex()
                .items_center()
                .pl(px(16.))
                .pr(px(4.))
                .gap(px(10.))
                .text_size(px(14.))
                .child(
                    lucide_icon(LucideIcon::AudioLines)
                        .size(px(19.))
                        .color(rgb(TEXT)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_ellipsis_start()
                        .child(text),
                )
                .child(
                    div()
                        .id("cancel-dictation")
                        .aria_label("Cancel dictation")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .px(px(12.))
                        .h_full()
                        .flex()
                        .items_center()
                        .font_weight(FontWeight::SEMIBOLD)
                        .active(|s| s.text_color(rgb(MUTED)))
                        .child("Cancel")
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.dictation.cancel();
                            cx.notify()
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Dictation, Phase, SpeechCommand, SpeechEvent::*};

    fn dictation() -> Dictation {
        Dictation {
            backend: Some(Box::new(|_, command| {
                if let SpeechCommand::Start(language) = command {
                    assert_eq!(language, "zh-CN");
                }
            })),
            ..Default::default()
        }
    }

    #[test]
    fn only_one_final_transcript_can_edit_the_current_draft() {
        let mut speech = dictation();
        speech.start("zh-CN");
        let id = speech.active.as_ref().unwrap().id;
        assert_eq!(speech.update(id, Listening), Ok(None));
        assert_eq!(speech.update(id, Partial("检查".into())), Ok(None));
        assert_eq!(speech.update(id, Finishing), Ok(None));
        assert_eq!(speech.update(id, Partial("检查中文".into())), Ok(None));
        speech.update(id, Listening).unwrap();
        let attempt = speech.active.as_ref().unwrap();
        assert!(attempt.phase == Phase::Finishing);
        assert_eq!(attempt.preview, "检查中文");
        assert_eq!(
            speech.update(id, Final("检查中文。".into())),
            Ok(Some("检查中文。".into()))
        );
        assert!(!speech.busy());
        assert_eq!(speech.update(id, Final("重复".into())), Ok(None));
    }

    #[test]
    fn permission_denial_and_empty_results_allow_retry() {
        let mut speech = dictation();
        for error in [Failed("Permission denied".into()), Final("  ".into())] {
            speech.start("zh-CN");
            let id = speech.active.as_ref().unwrap().id;
            assert!(speech.update(id, error).is_err());
            assert!(!speech.busy());
        }
    }

    #[test]
    fn old_callbacks_cannot_touch_a_new_editor_or_promote_a_partial() {
        let mut speech = dictation();
        speech.start("zh-CN");
        let first = speech.active.as_ref().unwrap().id;
        speech.cancel();
        speech.start("zh-CN");
        let next = speech.active.as_ref().unwrap().id;
        assert_ne!(first, next);
        for event in [Final("old".into()), Failed("old".into()), Cancelled] {
            assert_eq!(speech.update(first, event), Ok(None));
        }
        assert!(speech.busy());
        speech.update(next, Partial("provisional".into())).unwrap();
        assert!(speech.update(next, Failed("interrupted".into())).is_err());
        assert!(!speech.busy());
        assert_eq!(speech.update(next, Final("late".into())), Ok(None));
    }
}

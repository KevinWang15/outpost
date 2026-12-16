//! One history of opened session keys. The server inventory is authoritative:
//! a saved key can only open a session returned by a current login.
use super::*;
use serde_json::Value;

#[derive(Default)]
pub(super) struct Recent {
    pub keys: Vec<String>,
    pub positions: HashMap<String, (Viewport, Zoom)>,
    pub save_timer: Option<Task<()>>,
    pub pending: bool,
    pub swipe: f32,
}

impl Recent {
    pub fn visit(&mut self, key: &str) {
        self.keys.retain(|v| v != key);
        self.keys.insert(0, key.to_owned());
        if self.keys.len() > 32
            && let Some(last) = self.keys.pop()
        {
            self.positions.remove(&last);
        }
    }
    pub fn forget(&mut self, account: &Account) {
        self.keys.retain(|key| !account.owns_key(key));
        self.positions.retain(|key, _| !account.owns_key(key));
    }
}

impl Phone {
    fn current_draft(&self, drafts: &mut HashMap<String, (String, bool)>, cx: &App) {
        if let Some(selected) = &self.selected {
            let text = self.draft.read(cx).value();
            if !text.is_empty() {
                drafts.insert(
                    selected.id.clone(),
                    (
                        text.to_owned(),
                        self.live
                            .as_ref()
                            .is_some_and(|l| l.submitting || l.message.is_some()),
                    ),
                );
            }
        }
    }
    pub(super) fn saved_state(&self, cx: &App) -> LoginOperation {
        let Some(mut data) = self.logins.record() else {
            return LoginOperation::Clear;
        };
        let mut drafts = self.drafts.clone();
        self.current_draft(&mut drafts, cx);
        if let Some(peer) = &self.second {
            peer.read(cx).current_draft(&mut drafts, cx);
        }
        drafts.retain(|key, _| self.logins.remembers(key));
        data["drafts"] = serde_json::json!(drafts);
        data["recent"] = serde_json::json!(
            self.recent
                .keys
                .iter()
                .filter(|k| self.logins.remembers(k))
                .collect::<Vec<_>>()
        );
        LoginOperation::Write(data.to_string())
    }
    pub(super) fn restore_recent(&mut self, raw: &str) {
        let Ok(mut data) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        self.recent.keys = serde_json::from_value(data["recent"].take()).unwrap_or_default();
        self.recent.keys.retain(|key| self.logins.remembers(key));
        self.drafts = serde_json::from_value(data["drafts"].take()).unwrap_or_default();
        self.drafts.retain(|key, _| self.logins.remembers(key));
    }
    pub(super) fn queue_recent(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.parent.clone() {
            cx.defer(move |cx| {
                let _ = parent.update(cx, Self::queue_recent);
            });
            return;
        }
        if self.platform.is_none() || !self.logins.0.iter().any(|(_, keep)| *keep) {
            return;
        }
        self.recent.save_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(450))
                .await;
            let _ = this.update(cx, Self::persist_logins);
        }));
    }
    pub(super) fn flush_recent(&mut self, cx: &mut Context<Self>) {
        if self.recent.save_timer.is_some() {
            self.persist_logins(cx)
        }
    }
    pub(super) fn recent_swipe(&mut self, e: &ScrollEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() || self.page != Page::Terminal {
            return;
        }
        match e.touch_phase {
            TouchPhase::Started => self.recent.swipe = 0.,
            TouchPhase::Moved => self.recent.swipe += f32::from(e.delta.pixel_delta(px(16.)).x),
            TouchPhase::Ended => {
                let movement = std::mem::take(&mut self.recent.swipe);
                if movement.abs() < 42. {
                    return;
                }
                let mut others = self.recent.keys.iter().filter_map(|key| {
                    self.catalogue.sessions.iter().find(|v| {
                        v.id == *key && self.selected.as_ref().is_none_or(|s| s.id != *key)
                    })
                });
                let next = if movement > 0. {
                    others.next()
                } else {
                    others.next_back()
                };
                if let Some(choice) = next.cloned() {
                    w.haptic_feedback(HapticFeedback::Selection);
                    self.open(choice, w, cx);
                }
            }
            TouchPhase::Cancelled => self.recent.swipe = 0.,
        }
    }
}

//! Two visible terminals share the window, never a PTY. The second view owns
//! its connection, grid and input focus. Only the first owns the account store,
//! activity subscriptions and platform-wide services.
use super::*;

pub(super) const MIN_WIDTH: f32 = 760.;

impl Phone {
    pub(super) fn open_second(
        &mut self,
        choice: SessionChoice,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.owner(&choice) else {
            return;
        };
        if self.selected.as_ref().is_none_or(|v| v.id == choice.id) {
            return;
        }
        self.close_second(cx);
        self.dismiss_keyboard(w, cx);
        self.page = Page::Terminal;
        self.recent.visit(&choice.id);
        self.alerts.activity.dismiss(&choice.id);
        let parent = cx.weak_entity();
        self.second = Some(cx.new(|cx| {
            let mut peer = Phone::empty(w, cx);
            peer.parent = Some(parent);
            peer.account = Some(owner);
            peer.preferences = self.preferences;
            peer.surface_insets = self.surface_insets;
            peer.platform = self.platform.map(|mut hooks| {
                hooks.login_store = None;
                hooks.notifications = None;
                hooks
            });
            if let Some(draft) = self.drafts.remove(&choice.id) {
                peer.drafts.insert(choice.id.clone(), draft);
            }
            if let Some(pos) = self.recent.positions.remove(&choice.id) {
                peer.recent.positions.insert(choice.id.clone(), pos);
            }
            peer.enter_session(choice, StartPolicy::AttachOnly, cx);
            peer
        }));
        self.queue_recent(cx);
        cx.notify()
    }

    pub(super) fn close_second(&mut self, cx: &mut Context<Self>) {
        if let Some(peer) = self.second.take() {
            peer.update(cx, |s, cx| {
                s.detach_terminal(cx);
                self.drafts.extend(s.drafts.drain());
                self.recent.positions.extend(s.recent.positions.drain());
            });
            self.queue_recent(cx);
            cx.notify();
        }
    }

    pub(super) fn close_from_second(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.parent.clone() else {
            return;
        };
        let id = cx.entity_id();
        w.on_next_frame(move |w, cx| {
            let _ = parent.update(cx, |s, cx| {
                if s.second.as_ref().is_some_and(|pane| pane.entity_id() == id) {
                    s.close_second(cx);
                    s.dismiss_keyboard(w, cx);
                }
            });
        });
        cx.notify()
    }
}

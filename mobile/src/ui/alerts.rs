//! Foreground-only account subscription. Never attach a pane to monitor a session.
use super::connection::CLIENT;
use super::*;
use crate::activity::{Activity, Alert, Presentation};
use outpost_client::activity::Feed;
use outpost_protocol::activity::ActivityState;
use web_time::Instant;

#[derive(Default)]
pub(super) struct Foreground {
    pub activity: Activity,
    watch: Option<Task<()>>,
    pub loading: Option<Task<()>>,
    pub refresh_turn: Option<Task<()>>,
    pub offline: bool,
    deadline: Option<(String, Task<()>)>,
    last_chime: Option<Instant>,
}

impl Foreground {
    pub fn clear_banners(&mut self) {
        self.activity.clear_alerts();
        self.deadline = None;
    }

    pub fn pause(&mut self) {
        self.watch = None;
        self.loading = None;
        self.refresh_turn = None;
        self.clear_banners();
    }
}

impl Phone {
    pub(super) fn watch_activity(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        if !self.foreground || self.alerts.watch.is_some() {
            return;
        }
        let (tx, rx) = async_channel::bounded(64);
        // Dropping the GPUI task closes rx, which cancels the HTTP watch.
        CLIENT.spawn(async move { account.watch(tx).await });
        self.load_catalogue(self.page != Page::Sessions, cx);
        self.alerts.watch = Some(cx.spawn(async move |this, cx| {
            let mut connected_once = false;
            let mut tick = cx.background_executor().timer(Duration::from_secs(15));
            loop {
                let event = tokio::select! {
                    event = rx.recv() => event.ok(),
                    _ = &mut tick => {
                        tick = cx.background_executor().timer(Duration::from_secs(15));
                        if this.update(cx, Self::refresh_progress).is_err() {
                            break;
                        }
                        continue;
                    }
                };
                let closed = event.is_none();
                let result = this.update(cx, |s, cx| {
                    match event {
                        Some(Feed::Connected) => {
                            s.alerts.offline = false;
                            if connected_once || s.alerts.loading.is_none() {
                                s.load_catalogue(true, cx);
                            }
                            connected_once = true;
                        }
                        Some(Feed::Disconnected) | None => {
                            s.alerts.offline = true;
                            s.alerts.clear_banners();
                        }
                        Some(Feed::Change {
                            change,
                            timestamp_ms,
                            alert,
                        }) => {
                            s.on_activity(change, timestamp_ms, alert, cx);
                        }
                    }
                    cx.notify();
                });
                if result.is_err() || closed {
                    break;
                }
            }
        }));
    }

    // Progress-only reports deliberately stay off the account log.
    fn refresh_progress(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Sessions
            && self.alerts.loading.is_none()
            && (self.alerts.offline
                || self
                    .alerts
                    .activity
                    .statuses
                    .values()
                    .any(|a| a.state == ActivityState::Working))
        {
            self.load_catalogue(true, cx);
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load_catalogue(false, cx);
    }

    // The snapshot has its own lifetime. Reconciliation must never cancel a
    // terminal connection, launch, sign-in, or local draft.
    fn load_catalogue(&mut self, silent: bool, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        let revision = self.alerts.activity.revision();
        enum Refresh {
            Directory(Arc<Account>),
            Sessions(Catalogue),
        }
        let check_servers = !silent && self.page == Page::Sessions;
        let job = CLIENT.spawn(async move {
            if check_servers && let Some(next) = account.refreshed().await? {
                return Ok(Refresh::Directory(next));
            }
            account.catalogue().await.map(Refresh::Sessions)
        });
        if !silent && self.page != Page::Terminal {
            self.notice = None;
        }
        self.alerts.loading = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                s.alerts.loading = None;
                let silent = silent || s.page != Page::Sessions;
                match result {
                    Ok(Ok(Refresh::Directory(next))) if !silent && s.job.is_none() => {
                        if let Some(old) = &s.account {
                            s.drafts
                                .retain(|key, _| !old.owns_key(key) || next.owns_key(key));
                        }
                        s.save_login(next, cx);
                    }
                    Ok(Ok(Refresh::Sessions(mut list))) => {
                        if !silent {
                            s.notice = list.errors.first().cloned();
                        }
                        s.alerts
                            .activity
                            .snapshot(revision, std::mem::take(&mut list.activity));
                        s.catalogue = list;
                    }
                    Ok(Err(e)) if !silent => s.notice = Some(e.message),
                    Err(_) if !silent => s.notice = Some("Couldn’t refresh sessions.".into()),
                    _ => {}
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_activity(
        &mut self,
        change: outpost_client::activity::Change,
        time: i64,
        eligible: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = &self.account else { return };
        let key = account.session_key(&change);
        let viewing = self.selected.as_ref().is_some_and(|s| s.id == key);
        let listed = self.catalogue.sessions.iter().any(|s| s.id == key);
        let presentation = match self.page {
            _ if !eligible || viewing || !self.foreground => Presentation::Silent,
            Page::Terminal => Presentation::Banner,
            Page::Sessions => Presentation::List,
            _ => Presentation::Silent,
        };
        let item = Alert {
            key,
            title: change.session_name,
            machine: change.target_name,
            status: change.status,
            occurrence: change.occurrence_id,
        };
        let activity = &mut self.alerts.activity;
        let notify = activity.transition(item, time, presentation);
        if notify
            && activity.preferences.sound
            && self
                .alerts
                .last_chime
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(2))
            && let Some(platform) = self.platform
        {
            self.alerts.last_chime = Some(Instant::now());
            (platform.chime)();
        }
        if !listed && self.alerts.loading.is_none() {
            self.load_catalogue(true, cx);
        }
    }

    fn dismiss_alert(&mut self, cx: &mut Context<Self>) {
        self.alerts.deadline = None;
        if let Some(alert) = self.alerts.activity.current() {
            let key = alert.key.clone();
            self.alerts.activity.dismiss(&key);
        }
        cx.notify();
    }

    fn open_alert(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(alert) = self.alerts.activity.current() else {
            return;
        };
        let choice = self
            .catalogue
            .sessions
            .iter()
            .find(|v| v.id == alert.key)
            .cloned();
        self.dismiss_alert(cx);
        if let Some(choice) = choice {
            self.open(choice, w, cx);
        } else {
            // A new or removed session may be absent locally. Do not attach to
            // an arbitrary identifier supplied by a notification.
            self.back(w, cx);
            self.alerts.activity.needs_only = true;
        }
    }

    pub(super) fn alert_banner(
        &mut self,
        top: Pixels,
        left: Pixels,
        right: Pixels,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Some(alert) = self.alerts.activity.current() else {
            self.alerts.deadline = None;
            return None;
        };
        let token = alert
            .occurrence
            .clone()
            .unwrap_or_else(|| alert.key.clone());
        if self
            .alerts
            .deadline
            .as_ref()
            .is_none_or(|(id, _)| *id != token)
        {
            // Rendering an alert never acknowledges a completion or focuses a pane.
            let receipt = alert.occurrence.clone();
            cx.on_next_frame(w, move |s, w, _| {
                if w.is_window_active()
                    && s.foreground
                    && let Some(id) = receipt
                    && s.alerts
                        .activity
                        .current()
                        .and_then(|item| item.occurrence.as_ref())
                        == Some(&id)
                    && let Some(account) = s.account.clone()
                {
                    CLIENT.spawn(async move {
                        let _ = account.presented(&id).await;
                    });
                }
            });
            self.alerts.deadline = Some((
                token,
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(6)).await;
                    let _ = this.update(cx, |s, cx| s.dismiss_alert(cx));
                }),
            ));
        }

        // Absolute placement keeps the PTY dimensions stable when an alert comes and goes.
        Some(
            div()
                .id("activity-banner")
                .absolute()
                .occlude()
                .top(top + px(3.))
                .left(left + px(10.))
                .right(right + px(10.))
                .h(px(58.))
                .rounded(px(14.))
                .border_1()
                .border_color(rgb(0x484848))
                .bg(rgb(0x232323))
                .flex()
                .items_center()
                .pl(px(14.))
                .pr(px(4.))
                .gap(px(10.))
                .child(
                    lucide_icon(LucideIcon::BellRing)
                        .size(px(18.))
                        .color(rgb(WHITE)),
                )
                .child(
                    div()
                        .id("open-alert")
                        .h_full()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(3.))
                        .cursor_pointer()
                        .on_click(cx.listener(|s, _, w, cx| s.open_alert(w, cx)))
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(alert.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(0xc6c6c6))
                                .truncate()
                                .child(format!(
                                    "{}  ·  {}",
                                    super::sessions::activity_label(alert.status),
                                    alert.machine
                                )),
                        ),
                )
                .child(self.button(
                    "dismiss-alert",
                    LucideIcon::X,
                    "Dismiss alert",
                    |s, _, cx| s.dismiss_alert(cx),
                    cx,
                ))
                .into_any_element(),
        )
    }
}

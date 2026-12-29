//! Shared account subscriptions for foreground and local alerts. Never attach a pane to monitor a session.
use super::connection::CLIENT;
use super::*;
use crate::activity::{Activity, Alert, Presentation, UrgentBanner};
use outpost_client::activity::{Feed, UrgentAlert};
use outpost_protocol::activity::{ActivityState, UrgentAlertStyle};
use web_time::Instant;

#[derive(Default)]
pub(super) struct Foreground {
    pub activity: Activity,
    watch: Vec<Task<()>>,
    disconnected: std::collections::HashSet<usize>,
    pub offline: bool,
    deadline: Option<(String, Task<()>)>,
    last_chime: Option<Instant>,
}

impl Foreground {
    pub fn clear_banners(&mut self) {
        self.activity.clear_alerts();
        self.deadline = None;
    }
}

impl Phone {
    pub(super) fn pause_activity(&mut self) {
        self.alerts.watch.clear();
        self.servers.loading = None;
        self.servers.refresh_turn = None;
        self.alerts.clear_banners();
    }

    pub(super) fn watch_activity(&mut self, cx: &mut Context<Self>) {
        if self.parent.is_some() || self.account.is_none() || !self.foreground {
            return;
        }
        if !self.alerts.watch.is_empty() {
            self.load_catalogue(true, cx);
            return;
        }
        self.load_catalogue(self.page != Page::Sessions, cx);
        self.alerts.disconnected.clear();
        self.alerts.offline = false;
        // Each server owns a lightweight event stream, never a terminal.
        for (idx, account) in self.logins.servers().filter(|a| a.available()).enumerate() {
            let (tx, rx) = async_channel::bounded(64);
            let source = account.clone();
            CLIENT.spawn(async move { source.watch(tx).await });
            self.alerts.watch.push(cx.spawn(async move |this, cx| {
                let mut connected = false;
                loop {
                    let event = rx.recv().await.ok();
                    let closed = event.is_none();
                    let result = this.update(cx, |s, cx| {
                        match event {
                            Some(Feed::Connected) => {
                                s.alerts.disconnected.remove(&idx);
                                if connected && s.foreground && s.servers.loading.is_none() {
                                    s.load_catalogue(true, cx);
                                }
                                connected = true;
                            }
                            Some(Feed::Disconnected) | None => {
                                s.alerts.disconnected.insert(idx);
                            }
                            Some(Feed::Change {
                                change,
                                timestamp_ms,
                                alert,
                            }) => s.on_activity(&account, change, timestamp_ms, alert, cx),
                            Some(Feed::Alert { alert, .. }) => {
                                s.on_urgent_alert(&account, alert, cx)
                            }
                        }
                        s.alerts.offline = !s.alerts.disconnected.is_empty();
                        cx.notify();
                    });
                    if result.is_err() || closed {
                        break;
                    }
                }
            }));
        }
        self.alerts.watch.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(15))
                    .await;
                if this.update(cx, Self::refresh_progress).is_err() {
                    break;
                }
            }
        }));
    }

    // Progress-only reports deliberately stay off the account log.
    fn refresh_progress(&mut self, cx: &mut Context<Self>) {
        if self.foreground
            && self.page == Page::Sessions
            && self.servers.loading.is_none()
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

    fn on_activity(
        &mut self,
        account: &Account,
        change: outpost_client::activity::Change,
        time: i64,
        eligible: bool,
        cx: &mut Context<Self>,
    ) {
        let key = account.session_key(&change);
        let viewing = self.selected.as_ref().is_some_and(|s| s.id == key)
            || self
                .second
                .as_ref()
                .is_some_and(|peer| peer.read(cx).selected.as_ref().is_some_and(|v| v.id == key));
        let listed = self.catalogue.sessions.iter().any(|s| s.id == key);
        let presentation = match self.page {
            _ if !eligible => Presentation::Silent,
            _ if !self.foreground && self.notifications.active() => Presentation::List,
            _ if viewing || !self.foreground => Presentation::Silent,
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
        if notify && !self.foreground {
            self.notifications
                .show(change.status.state, activity.preferences.sound);
        } else if notify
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
        if self.foreground && !listed && self.servers.loading.is_none() {
            self.load_catalogue(true, cx);
        }
    }

    fn on_urgent_alert(
        &mut self,
        account: &Account,
        alert: UrgentAlert,
        cx: &mut Context<Self>,
    ) {
        let key = account.alert_session_key(&alert);
        let listed = self.catalogue.sessions.iter().any(|s| s.id == key);
        let banner = UrgentBanner {
            id: alert.alert_id,
            key,
            style: alert.style,
            badge: alert.badge,
            title: alert.title,
            message: alert.message,
            machine: alert.target_name,
            session_name: alert.session_name,
            url: alert.url,
            action_label: alert.action_label,
        };
        let pushed = self.alerts.activity.push_urgent(banner);
        if pushed {
            let sound = self.alerts.activity.preferences.sound;
            if !self.foreground {
                self.notifications.show(ActivityState::Error, sound);
            } else if sound && let Some(platform) = self.platform {
                self.alerts.last_chime = Some(Instant::now());
                (platform.chime)();
            }
        }
        if self.foreground && !listed && self.servers.loading.is_none() {
            self.load_catalogue(true, cx);
        }
    }

    fn dismiss_urgent_alert(&mut self, cx: &mut Context<Self>) {
        if let Some(alert) = self.alerts.activity.current_urgent() {
            let id = alert.id.clone();
            self.alerts.activity.dismiss_urgent(&id);
        }
        cx.notify();
    }

    fn open_urgent_alert(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(alert) = self.alerts.activity.current_urgent().cloned() else {
            return;
        };
        let choice = self
            .catalogue
            .sessions
            .iter()
            .find(|v| v.id == alert.key)
            .cloned();
        self.alerts.activity.dismiss_urgent(&alert.id);
        if let Some(choice) = choice {
            self.open(choice, w, cx);
        } else {
            self.back(w, cx);
            self.alerts.activity.needs_only = true;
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
        if let Some(urgent) = self.alerts.activity.current_urgent().cloned() {
            self.alerts.deadline = None;
            let (accent, border, default_badge, icon) = match urgent.style {
                UrgentAlertStyle::Incident => (
                    rgb(0xef4444),
                    rgb(0xdc2626),
                    "INCIDENT",
                    LucideIcon::Siren,
                ),
                UrgentAlertStyle::Approval => (
                    rgb(0xf59e0b),
                    rgb(0xd97706),
                    "APPROVAL NEEDED",
                    LucideIcon::ShieldCheck,
                ),
                UrgentAlertStyle::Warning => (
                    rgb(0xf97316),
                    rgb(0xea580c),
                    "URGENT WARNING",
                    LucideIcon::TriangleExclamationPoint,
                ),
                UrgentAlertStyle::Spotlight => (
                    rgb(0x6366f1),
                    rgb(0x4f46e5),
                    "URGENT",
                    LucideIcon::Sparkles,
                ),
            };
            let badge = urgent
                .badge
                .as_deref()
                .map(|b| b.to_uppercase())
                .unwrap_or_else(|| default_badge.to_owned());
            let source = if urgent.machine.is_empty() {
                urgent.session_name.clone()
            } else {
                format!("{} · {}", urgent.machine, urgent.session_name)
            };
            let url_action = urgent.url.clone().map(|url| {
                let label = urgent
                    .action_label
                    .clone()
                    .unwrap_or_else(|| "Open link".into());
                let fg = if urgent.style == UrgentAlertStyle::Approval {
                    rgb(0x111111)
                } else {
                    rgb(0xffffff)
                };
                div()
                    .id("open-urgent-url")
                    .role(Role::Button)
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(8.))
                    .bg(accent)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .child(label)
            });

            return Some(
                div()
                    .id("urgent-activity-banner")
                    .absolute()
                    .occlude()
                    .top(top + px(4.))
                    .left(left + px(6.))
                    .right(right + px(6.))
                    .rounded(px(14.))
                    .border_2()
                    .border_color(border)
                    .bg(rgb(0x18181b))
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(10.))
                            .child(
                                div()
                                    .id("open-urgent-alert")
                                    .role(Role::Button)
                                    .aria_label(format!("{badge}: {}", urgent.title))
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_start()
                                    .gap(px(10.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|s, _, w, cx| s.open_urgent_alert(w, cx)))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .flex_shrink_0()
                                            .size(px(36.))
                                            .rounded(px(10.))
                                            .bg(accent)
                                            .child(lucide_icon(icon).size(px(20.)).color(rgb(
                                                if urgent.style == UrgentAlertStyle::Approval {
                                                    0x111111
                                                } else {
                                                    0xffffff
                                                },
                                            ))),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.))
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(accent)
                                                    .truncate()
                                                    .child(format!("{badge}  ·  {source}")),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(15.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(0xfafafa))
                                                    .truncate()
                                                    .child(urgent.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .text_color(rgb(0xd4d4d8))
                                                    .child(urgent.message.clone()),
                                            ),
                                    ),
                            )
                            .child(self.button(
                                "dismiss-urgent-alert",
                                LucideIcon::X,
                                "Dismiss urgent alert",
                                |s, _, cx| s.dismiss_urgent_alert(cx),
                                cx,
                            )),
                    )
                    .when_some(url_action, |el, btn| {
                        el.child(div().flex().items_center().gap(px(8.)).child(btn))
                    })
                    .into_any_element(),
            );
        }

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
            let recipient = self.logins.servers().find(|a| {
                outpost_client::auth::saved_session(&alert.key).is_some_and(|v| a.owns_session(&v))
            });
            cx.on_next_frame(w, move |s, w, _| {
                if w.is_window_active()
                    && s.foreground
                    && let Some(id) = receipt
                    && s.alerts
                        .activity
                        .current()
                        .and_then(|item| item.occurrence.as_ref())
                        == Some(&id)
                    && let Some(account) = recipient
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

        let status = super::sessions::activity_label(alert.status);
        let detail = if alert.machine.is_empty() {
            status
        } else {
            format!("{status}  ·  {}", alert.machine)
        };
        // Absolute placement keeps the PTY dimensions stable when an alert comes and goes.
        Some(
            div()
                .id("activity-banner")
                .absolute()
                .occlude()
                .top(top + px(3.))
                .left(left + px(6.))
                .right(right + px(6.))
                .h(px(58.))
                .rounded(px(14.))
                .border_1()
                .border_color(rgb(0x484848))
                .bg(rgb(0x232323))
                .flex()
                .items_center()
                .pr(px(4.))
                .child(
                    div()
                        .id("open-alert")
                        .role(Role::Button)
                        .aria_label(format!("Open {}, {detail}", alert.title))
                        .h_full()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .pl(px(12.))
                        .gap(px(10.))
                        .rounded(px(13.))
                        .cursor_pointer()
                        .active(|d| d.bg(rgb(STROKE)))
                        .on_click(cx.listener(|s, _, w, cx| s.open_alert(w, cx)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .size(px(34.))
                                .rounded_full()
                                .bg(rgb(TEXT))
                                .child(
                                    lucide_icon(super::sessions::marker(alert.status))
                                        .size(px(20.))
                                        .color(rgb(BLACK)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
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
                                        .child(detail),
                                ),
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

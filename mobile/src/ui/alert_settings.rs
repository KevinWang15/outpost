//! Per-device preferences for in-app and local notifications.
use super::{controls::*, *};

#[derive(Clone, Copy)]
enum Setting {
    Alerts,
    Device,
    Completions,
    Sound,
}

impl Phone {
    fn toggle_alert(&mut self, setting: Setting, cx: &mut Context<Self>) {
        let options = &mut self.alerts.activity.preferences;
        match setting {
            Setting::Device => self.notifications.set(!self.notifications.enabled),
            Setting::Alerts => options.muted = !options.muted,
            Setting::Completions => options.completions = !options.completions,
            Setting::Sound => options.sound = !options.sound,
        }
        self.persist_preferences();
        cx.notify();
    }

    pub(super) fn alert_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let options = self.alerts.activity.preferences;
        let rows = [
            (
                Setting::Alerts,
                LucideIcon::Bell,
                "Allow alerts",
                !options.muted,
            ),
            (
                Setting::Completions,
                LucideIcon::CircleCheck,
                "Turn finished",
                options.completions,
            ),
            (
                Setting::Sound,
                LucideIcon::Volume2,
                "Play sound",
                options.sound,
            ),
        ];
        let mut group = mobile::grouped_list().title("Agent alerts");
        for (idx, (setting, icon, label, enabled)) in rows.into_iter().enumerate() {
            group = group.child(self.alert_row(idx, setting, icon, label, enabled, cx));
        }
        let mut body = div()
            .pt(px(20.))
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(group.footer(
                "Alerts apply only to this device. Session status is always visible in Sessions.",
            ));
        if self.notifications.deliver.is_some() {
            let explanation = if self.notifications.denied {
                "Allow notifications in device settings, then try again."
            } else {
                "Local alerts work while Outpost is running. They pause when the system suspends the app."
            };
            body = body.child(
                mobile::grouped_list()
                    .title("When you leave the app")
                    .child(self.alert_row(
                        rows.len(),
                        Setting::Device,
                        LucideIcon::Smartphone,
                        "Device notifications",
                        self.notifications.enabled,
                        cx,
                    ))
                    .footer(explanation),
            );
        }
        self.panel("Notifications", cx)
            .child(scroll("alert-settings", body))
    }

    fn alert_row(
        &self,
        idx: usize,
        setting: Setting,
        icon: LucideIcon,
        label: &'static str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let disabled =
            self.alerts.activity.preferences.muted && !matches!(setting, Setting::Alerts);
        toggle_row(("alert-choice", idx), icon, label, enabled)
            .h(px(58.))
            .when(disabled, |s| s.opacity(0.45))
            .when(!disabled, |s| {
                s.on_click(cx.listener(move |s, _, w, cx| {
                    w.haptic_feedback(HapticFeedback::Selection);
                    s.toggle_alert(setting, cx)
                }))
            })
    }
}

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
            Setting::Alerts => {
                options.muted = !options.muted;
                if options.muted {
                    self.alerts.clear_banners();
                }
            }
            Setting::Completions => options.completions = !options.completions,
            Setting::Sound => {
                options.sound = !options.sound;
                if options.sound
                    && let Some(platform) = self.platform
                {
                    (platform.chime)();
                }
            }
        }
        self.persist_preferences();
        cx.notify();
    }

    pub(super) fn alert_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let options = self.alerts.activity.preferences;
        let device = &self.notifications;
        let summary = if options.muted {
            "Alerts are off on this device. Sessions still shows which agents need you."
        } else {
            "Get alerts for questions, approvals, sign-ins and errors across all signed-in servers."
        };
        let mut body = div()
            .pt(px(20.))
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                mobile::grouped_list()
                    .title("On this device")
                    .child(self.alert_row(
                        Setting::Alerts,
                        if options.muted {
                            LucideIcon::BellOff
                        } else {
                            LucideIcon::Bell
                        },
                        "Allow alerts",
                        !options.muted,
                        cx,
                    ))
                    .footer(summary),
            )
            .child(
                mobile::grouped_list()
                    .title("Alert options")
                    .child(self.alert_row(
                        Setting::Completions,
                        LucideIcon::CircleCheck,
                        "Turn finished",
                        options.completions,
                        cx,
                    ))
                    .child(self.alert_row(
                        Setting::Sound,
                        if options.sound {
                            LucideIcon::Volume2
                        } else {
                            LucideIcon::VolumeOff
                        },
                        "Play sound",
                        options.sound,
                        cx,
                    )),
            );
        if device.deliver.is_some() {
            let explanation = if device.denied {
                "Notifications are blocked. Allow them in your device settings, then turn this back on."
            } else {
                "While Outpost runs in the background, alerts hide session names and messages. They pause when the system suspends the app."
            };
            body = body.child(
                mobile::grouped_list()
                    .title("In the background")
                    .child(self.alert_row(
                        Setting::Device,
                        LucideIcon::Smartphone,
                        "Device notifications",
                        device.enabled,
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
        setting: Setting,
        icon: LucideIcon,
        label: &'static str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let disabled =
            self.alerts.activity.preferences.muted && !matches!(setting, Setting::Alerts);
        toggle_row(("alert-choice", setting as usize), icon, label, enabled)
            .h(px(58.))
            .when(disabled, |s| {
                s.opacity(0.55)
                    .aria_description("Allow alerts to change this setting")
            })
            .when(!disabled, |s| {
                s.on_click(cx.listener(move |s, _, w, cx| {
                    w.haptic_feedback(HapticFeedback::Selection);
                    s.toggle_alert(setting, cx)
                }))
            })
    }
}

//! On-device preferences for foreground interruptions.
use super::{controls::*, *};

#[derive(Clone, Copy)]
enum Setting {
    Alerts,
    Completions,
    Sound,
}

impl Phone {
    pub(super) fn close_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.page = match self.page {
            Page::Alerts {
                from_accounts: true,
            } => Page::Accounts,
            _ => Page::Sessions,
        };
        cx.notify();
    }

    fn toggle_alert(&mut self, setting: Setting, cx: &mut Context<Self>) {
        let options = &mut self.alerts.activity.preferences;
        match setting {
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
                "Agent needs you",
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
        let choices = rows
            .into_iter()
            .enumerate()
            .map(|(idx, (setting, icon, label, enabled))| {
                let disabled = options.muted && idx != 0;
                toggle_row(("alert-choice", idx), icon, label, enabled)
                    .h(px(58.))
                    .when(disabled, |s| s.opacity(0.45))
                    .when(!disabled, |s| {
                        s.on_click(cx.listener(move |s, _, w, cx| {
                            w.haptic_feedback(HapticFeedback::Selection);
                            s.toggle_alert(setting, cx)
                        }))
                    })
            });
        let body = div().pt(px(20.)).child(
            mobile::grouped_list().title("While Outpost is open")
                .children(choices)
                .footer("Alerts apply only to this device. Session status is always visible in Sessions.")
        );
        self.panel("In-app alerts", Self::close_settings, cx)
            .child(scroll("alert-settings", body))
    }
}

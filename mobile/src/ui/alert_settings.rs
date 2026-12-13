//! On-device preferences for foreground interruptions.
use super::*;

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
        let header = div()
            .flex()
            .items_center()
            .h(px(62.))
            .px(px(4.))
            .gap(px(6.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(self.button(
                "back",
                LucideIcon::ChevronLeft,
                "Back to sessions",
                Self::close_settings,
                cx,
            ))
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("In-app alerts"),
            );
        let choices = rows
            .into_iter()
            .enumerate()
            .map(|(idx, (setting, icon, label, enabled))| {
                let disabled = options.muted && idx != 0;
                let switch = div()
                    .flex()
                    .items_center()
                    .w(px(46.))
                    .h(px(28.))
                    .rounded_full()
                    .px(px(3.))
                    .bg(rgb(if enabled { TEXT } else { 0x474747 }))
                    .when(enabled, |s| s.justify_end())
                    .child(div().size(px(22.)).rounded_full().bg(rgb(if enabled {
                        BLACK
                    } else {
                        TEXT
                    })));
                div()
                    .id(("alert-choice", idx))
                    .aria_label(label)
                    .aria_selected(enabled)
                    .h(px(60.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .text_size(px(16.))
                    .when(idx > 0, |s| s.border_t_1().border_color(rgb(0x2c2c2c)))
                    .when(disabled, |s| s.opacity(0.45))
                    .when(!disabled, |s| {
                        s.cursor_pointer()
                            .on_click(cx.listener(move |s, _, _, cx| s.toggle_alert(setting, cx)))
                    })
                    .child(lucide_icon(icon).size(px(19.)).color(rgb(TEXT)))
                    .child(div().flex_1().child(label))
                    .child(switch)
            });
        let intro =
            "While Outpost is open, get an alert when another agent needs input or hits an error.";
        let note =
            "These settings apply to this device. You can always see status updates in Sessions.";
        let body = div()
            .id("preferences")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .p(px(20.))
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(rgb(MUTED))
                    .mb(px(18.))
                    .child(intro),
            )
            .child(
                div()
                    .rounded(px(16.))
                    .bg(rgb(0x191919))
                    .px(px(16.))
                    .children(choices),
            )
            .child(
                div()
                    .mt(px(16.))
                    .text_color(rgb(MUTED))
                    .text_size(px(13.))
                    .child(note),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(body)
    }
}

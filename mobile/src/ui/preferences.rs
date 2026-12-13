//! Defaults for the phone's grid and outgoing image attachments.
use super::{controls::*, *};
use outpost_native_ui::image_paste::ImagePasteQuality::{self, *};

const FONTS: [f32; 6] = [Zoom::BASE_SIZE, 8., 9., 11., 12., 14.];
const HISTORY: [u32; 4] = [
    outpost_protocol::terminal::DEFAULT_SCROLLBACK,
    2_000,
    25_000,
    50_000,
];
const QUALITY: [ImagePasteQuality; 3] = [Auto, Original, Bandwidth];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TerminalPreferences {
    pub font_size: f32,
    pub history: u32,
    pub quality: ImagePasteQuality,
}
impl Default for TerminalPreferences {
    fn default() -> Self {
        Self::load(0)
    }
}
impl TerminalPreferences {
    // Low three bits are reserved for the alert choices.
    pub fn load(bits: u16) -> Self {
        Self {
            font_size: *FONTS.get(((bits >> 3) & 7) as usize).unwrap_or(&FONTS[0]),
            history: HISTORY[((bits >> 6) & 3) as usize],
            quality: *QUALITY.get(((bits >> 8) & 3) as usize).unwrap_or(&Auto),
        }
    }
    fn bits(self) -> u16 {
        let font = FONTS
            .iter()
            .position(|p| *p == self.font_size)
            .unwrap_or_default();
        let history = HISTORY
            .iter()
            .position(|p| *p == self.history)
            .unwrap_or_default();
        let quality = QUALITY
            .iter()
            .position(|p| *p == self.quality)
            .unwrap_or_default();
        ((font << 3) | (history << 6) | (quality << 8)) as u16
    }
}
impl Phone {
    pub(super) fn persist_preferences(&self) {
        if let Some(platform) = self.platform {
            (platform.settings)(Some(
                self.preferences.bits() | u16::from(self.alerts.activity.preferences.bits()),
            ));
        }
    }
    pub(super) fn close_preferences(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.page = if self.selected.is_some() {
            Page::Menu
        } else {
            Page::Accounts
        };
        cx.notify();
    }
    fn update_preferences(&mut self, next: TerminalPreferences, cx: &mut Context<Self>) {
        if self.preferences.history != next.history {
            self.screen.set_history(next.history);
            if let Some(live) = &self.live {
                live.set_history(next.history);
            }
        }
        self.preferences = next;
        self.persist_preferences();
        self.reset_view();
        cx.notify();
    }
    pub(super) fn terminal_preferences(&self, cx: &mut Context<Self>) -> Div {
        let prefs = self.preferences;
        let mut sizes = group().flex_row().p(px(4.));
        for (i, points) in [8., 9., Zoom::BASE_SIZE, 11., 12., 14.]
            .into_iter()
            .enumerate()
        {
            let active = prefs.font_size == points;
            sizes = sizes.child(
                div()
                    .id(("font-size", i))
                    .flex_1()
                    .h(px(44.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .aria_selected(active)
                    .when(active, |d| d.bg(rgb(TEXT)).text_color(rgb(BLACK)))
                    .child(format!("{points:.0}"))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.update_preferences(
                            TerminalPreferences {
                                font_size: points,
                                ..prefs
                            },
                            cx,
                        )
                    })),
            );
        }
        let mut history = group();
        for (i, lines) in [2000, 10_000, 25_000, 50_000].into_iter().enumerate() {
            let selected = prefs.history == lines;
            history = history.child(
                row(
                    ("lines", i),
                    LucideIcon::List,
                    format!("{},000 lines", lines / 1000),
                )
                .aria_selected(selected)
                .when(selected, |d| {
                    d.child(
                        lucide_icon(LucideIcon::Check)
                            .size(px(17.))
                            .color(rgb(TEXT)),
                    )
                })
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.update_preferences(
                        TerminalPreferences {
                            history: lines,
                            ..prefs
                        },
                        cx,
                    )
                })),
            );
        }
        let mut quality = group();
        for (i, (setting, name)) in [
            (Auto, "Automatic"),
            (Original, "Original"),
            (Bandwidth, "Save bandwidth"),
        ]
        .into_iter()
        .enumerate()
        {
            let selected = prefs.quality == setting;
            quality = quality.child(
                row(("quality", i), LucideIcon::Image, name)
                    .aria_selected(selected)
                    .when(selected, |d| {
                        d.child(
                            lucide_icon(LucideIcon::Check)
                                .size(px(17.))
                                .color(rgb(TEXT)),
                        )
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.update_preferences(
                            TerminalPreferences {
                                quality: setting,
                                ..prefs
                            },
                            cx,
                        )
                    })),
            );
        }
        let reset = row("reset", LucideIcon::RotateCw, "Reset terminal preferences")
            .on_click(cx.listener(|s, _, _, cx| s.update_preferences(Default::default(), cx)));
        let body = div()
            .child(section("Terminal text size"))
            .child(sizes)
            .child(hint(
                "Changes how many columns fit when the phone takes focus. Pinch to zoom without resizing.",
            ))
            .child(section("Scrollback history"))
            .child(history)
            .child(section("Clipboard images"))
            .child(quality)
            .child(group().mt(px(16.)).child(reset));
        self.panel("Terminal preferences", Self::close_preferences, cx)
            .child(scroll("terminal-preferences", body))
    }
}

#[cfg(test)]
mod tests {
    use super::{FONTS, HISTORY, QUALITY, TerminalPreferences};
    #[test]
    fn settings_are_independent_of_alerts() {
        for font_size in FONTS {
            for history in HISTORY {
                for quality in QUALITY {
                    let p = TerminalPreferences {
                        font_size,
                        history,
                        quality,
                    };
                    assert_eq!(p.bits() & 7, 0);
                    assert_eq!(TerminalPreferences::load(p.bits() | 7), p);
                }
            }
        }
    }
}

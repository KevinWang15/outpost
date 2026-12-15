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
const LANGUAGES: [&str; 3] = ["", "en-US", "zh-CN"];
const QUALITY: [ImagePasteQuality; 3] = [Auto, Original, Bandwidth];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TerminalPreferences {
    pub font_size: f32,
    pub history: u32,
    pub quality: ImagePasteQuality,
    pub language: &'static str,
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
            language: LANGUAGES
                .get(((bits >> 10) & 3) as usize)
                .copied()
                .unwrap_or_default(),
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
        let language = LANGUAGES
            .iter()
            .position(|l| *l == self.language)
            .unwrap_or_default();
        ((font << 3) | (history << 6) | (quality << 8) | (language << 10)) as u16
    }
}
fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: impl IntoIterator<Item = T>,
    selected: T,
    label: impl Fn(T) -> String,
    update: fn(&mut TerminalPreferences, T),
    cx: &mut Context<Phone>,
) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .rounded(px(16.))
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
        .p(px(4.))
        .children(options.into_iter().enumerate().map(|(i, value)| {
            let active = value == selected;
            let text = label(value);
            div()
                .id((id, i))
                .aria_label(text.clone())
                .aria_selected(active)
                .flex_1()
                .h(px(44.))
                .rounded(px(11.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .when(active, |d| d.bg(rgb(TEXT)).text_color(rgb(BLACK)))
                .when(!active, |d| d.active(|s| s.bg(rgb(BORDER))))
                .child(text)
                .on_click(cx.listener(move |s, _, w, cx| {
                    if !active {
                        w.haptic_feedback(HapticFeedback::Selection);
                    }
                    let mut prefs = s.preferences;
                    update(&mut prefs, value);
                    s.update_preferences(prefs, cx);
                }))
        }))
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
    pub(super) fn terminal_preferences(&self, width: Pixels, cx: &mut Context<Self>) -> Div {
        let prefs = self.preferences;
        let cell = outpost_terminal_view::paint::cell_size(prefs.font_size, cx.text_system());
        let columns = (width - px(2. * super::terminal::GUTTER)) / cell.width;
        let sample = div()
            .mt(px(12.))
            .px(px(14.))
            .py(px(12.))
            .rounded(px(13.))
            .border_1()
            .border_color(rgb(BORDER))
            .font_family(FAMILY)
            .text_size(px(prefs.font_size))
            .line_height(cell.height)
            .child(div().truncate().child("~ $ git status --short"))
            .child(
                div()
                    .truncate()
                    .text_color(rgb(MUTED))
                    .child(" M src/main.rs"),
            )
            .child("~ $ ▌");
        let sizes = segmented(
            "font-size",
            [8., 9., Zoom::BASE_SIZE, 11., 12., 14.],
            prefs.font_size,
            |points| format!("{points:.0}"),
            |p, points| p.font_size = points,
            cx,
        );
        let history = segmented(
            "lines",
            [2000, 10_000, 25_000, 50_000],
            prefs.history,
            |lines| format!("{}k", lines / 1000),
            |p, lines| p.history = lines,
            cx,
        );
        let mut quality = mobile::grouped_list().title("Clipboard images").footer(
            "Automatic keeps small images intact and compresses large screenshots before upload.",
        );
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
                check(
                    row(
                        ("quality", i),
                        match setting {
                            Auto => LucideIcon::Image,
                            Original => LucideIcon::Maximize,
                            Bandwidth => LucideIcon::Signal,
                        },
                        name,
                    ),
                    selected,
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    if !selected {
                        w.haptic_feedback(HapticFeedback::Selection);
                    }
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
            .child(div().flex().items_center().justify_between()
                .child(section("Text size"))
                .child(section(format!("{} columns", columns as u16)).text_color(rgb(MUTED)).font_weight(FontWeight::NORMAL)))
            .child(sizes)
            .child(sample)
            .child(hint("Text size sets the grid when this phone takes focus. Pinch to zoom without resizing."))
            .child(section("Scrollback lines"))
            .child(history)
            .when(self.dictation.backend.is_some(), |body| body
                .child(section("Dictation language"))
                .child(segmented("dictation-language", LANGUAGES, prefs.language,
                    |tag| match tag { "en-US" => "English", "zh-CN" => "普通话", _ => "Device" }.into(),
                    |p, tag| p.language = tag, cx))
                .child(hint("Tap the mic in Compose to dictate on this device. Review the draft before sending.")))
            .child(div().mt(px(20.)).child(quality))
            .child(standalone_row(reset));
        self.panel("Terminal preferences", Self::close_preferences, cx)
            .child(scroll("terminal-preferences", body))
    }
}

#[cfg(test)]
mod tests {
    use super::{FONTS, HISTORY, LANGUAGES, QUALITY, TerminalPreferences};
    #[test]
    fn settings_are_independent_of_alerts() {
        for font_size in FONTS {
            for history in HISTORY {
                for quality in QUALITY {
                    for language in LANGUAGES {
                        let p = TerminalPreferences {
                            language,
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
}

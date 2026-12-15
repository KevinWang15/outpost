//! Terminal-only keyboard. The system IME still owns text composition.
use super::*;
use alacritty_terminal::term::TermMode;
use outpost_terminal_view::keys;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Layer {
    #[default]
    Letters,
    Symbols,
    Functions,
}

#[derive(Clone, Copy)]
enum Key {
    Char(char),
    Named(&'static str),
    Ctrl,
    Alt,
    Shift,
    Layer(Layer),
}

use Key::{Alt, Char, Ctrl, Named, Shift};

const QUICK: [Key; 6] = [
    Named("escape"),
    Named("tab"),
    Named("left"),
    Named("up"),
    Named("down"),
    Named("right"),
];

#[derive(Default)]
pub(super) struct Keyboard {
    layer: Layer,
    modifiers: Modifiers,
}

impl Keyboard {
    /// Modifiers latch for one key. Changing layers doesn't consume them.
    fn tap(&mut self, key: Key) -> Option<Keystroke> {
        let (key, key_char) = match key {
            Ctrl => {
                self.modifiers.control ^= true;
                return None;
            }
            Alt => {
                self.modifiers.alt ^= true;
                return None;
            }
            Shift => {
                self.modifiers.shift ^= true;
                return None;
            }
            Key::Layer(layer) => {
                self.layer = if self.layer == layer {
                    Layer::Letters
                } else {
                    layer
                };
                return None;
            }
            Char(c) => (c.to_ascii_lowercase().to_string(), Some(c.to_string())),
            Named("space") => ("space".into(), Some(" ".into())),
            Named(name) => (name.into(), None),
        };
        Some(Keystroke {
            key,
            key_char,
            modifiers: std::mem::take(&mut self.modifiers),
        })
    }

    fn rows(&self) -> [Vec<Key>; 3] {
        let shift = self.modifiers.shift;
        let [first, second, middle] = match self.layer {
            Layer::Letters => ["qwertyuiop", "asdfghjkl", "zxcvbnm"].map(|row| {
                row.chars()
                    .map(|c| Char(if shift { c.to_ascii_uppercase() } else { c }))
                    .collect()
            }),
            Layer::Symbols => {
                let rows = if shift {
                    ["!@#$%^&*()", "[]{}<>|\\~`", "+-=/?.,"]
                } else {
                    ["1234567890", "-/:;()$&@\"", ".,?!'_="]
                };
                rows.map(|row| row.chars().map(Char).collect())
            }
            Layer::Functions => [
                ["f1", "f2", "f3", "f4", "f5", "f6"],
                ["f7", "f8", "f9", "f10", "f11", "f12"],
                ["insert", "home", "end", "pageup", "pagedown", "delete"],
            ]
            .map(|row| row.into_iter().map(Named).collect()),
        };
        let mut last = vec![Shift];
        last.extend(middle);
        last.push(Named("backspace"));
        [first, second, last]
    }

    fn selected(&self, key: Key) -> bool {
        match key {
            Ctrl => self.modifiers.control,
            Alt => self.modifiers.alt,
            Shift => self.modifiers.shift,
            Key::Layer(layer) => self.layer == layer,
            _ => false,
        }
    }
}

// Soft keys and hardware keys both go through the native terminal encoder.
// Printable characters from the soft keyboard are already committed text.
fn terminal_bytes(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    keys::encode(key, mode).or_else(|| {
        if key.modifiers.platform || key.modifiers.control || key.modifiers.alt {
            return None;
        }
        key.key_char.as_ref().map(|s| s.as_bytes().to_vec())
    })
}

impl Phone {
    pub(super) fn send_key(&mut self, key: &Keystroke, cx: &mut Context<Self>) {
        if let Some(data) = terminal_bytes(key, *self.screen.viewer.term().mode()) {
            self.write_terminal(data, cx);
        }
    }

    fn keycap(&self, key: Key, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = self.keyboard.selected(key);
        let label: SharedString = match key {
            Char(c) => c.to_string().into(),
            Named("escape") => "Esc".into(),
            Named("pageup") => "PgUp".into(),
            Named("pagedown") => "PgDn".into(),
            Named("insert") => "Ins".into(),
            Named("delete") => "Del".into(),
            Named("home") => "Home".into(),
            Named("end") => "End".into(),
            Named("tab") => "Tab".into(),
            Named(name) if name.starts_with('f') => name.to_ascii_uppercase().into(),
            Named(name) => name.into(),
            Ctrl => "Ctrl".into(),
            Alt => "Alt".into(),
            Shift => "Shift".into(),
            Key::Layer(_) if selected => "ABC".into(),
            Key::Layer(Layer::Symbols) => "123".into(),
            Key::Layer(_) => "Fn".into(),
        };
        let icon = match key {
            Named("left") => Some(LucideIcon::ArrowLeft),
            Named("right") => Some(LucideIcon::ArrowRight),
            Named("up") => Some(LucideIcon::ArrowUp),
            Named("down") => Some(LucideIcon::ArrowDown),
            Named("backspace") => Some(LucideIcon::Delete),
            Named("enter") => Some(LucideIcon::CornerDownLeft),
            Shift => Some(LucideIcon::ArrowBigUp),
            _ => None,
        };
        let enabled = self.can_type();
        let active = selected && !matches!(key, Key::Layer(_));
        let color = if !enabled {
            MUTED
        } else if active {
            BLACK
        } else {
            TEXT
        };
        let weight = match key {
            Named("space") => 2.6,
            Named("enter") => 1.35,
            Shift | Named("backspace") if self.keyboard.layer != Layer::Functions => 1.5,
            _ => 1.,
        };
        let background = match key {
            _ if active => WHITE,
            Char(_) | Named("space") => 0x373737,
            _ => BORDER,
        };
        div()
            .id(label.clone())
            .aria_label(label.clone())
            .when(matches!(key, Ctrl | Alt | Shift), |d| {
                d.aria_selected(selected)
            })
            .flex_1()
            .flex_grow(weight)
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .bg(rgb(background))
            .text_size(px(match key {
                Char(_) => 19.,
                Named("home" | "pageup" | "pagedown") => 12.,
                _ => 14.,
            }))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(color))
            .when_some(icon, |d, icon| {
                d.child(lucide_icon(icon).size(px(18.)).color(rgb(color)))
            })
            .when(icon.is_none(), |d| d.child(label))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .active(|d| d.bg(rgb(0x595959)))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(stroke) = s.keyboard.tap(key) {
                            s.send_key(&stroke, cx);
                        }
                        cx.notify();
                    }))
            })
    }

    fn key_row(
        &self,
        keys: impl IntoIterator<Item = Key>,
        height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .h(height)
            .gap(px(4.))
            .children(keys.into_iter().map(|key| self.keycap(key, cx)))
    }

    pub(super) fn direct_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .px(px(6.))
            .h(px(super::chrome::TOOLBAR_HEIGHT))
            .child(self.key_row(QUICK, px(44.), cx).flex_1())
            .child(self.button(
                "keys",
                LucideIcon::SquareTerminal,
                "Show terminal keyboard",
                |s, w, cx| s.set_tool(Tool::Keys, w, cx),
                cx,
            ))
            .child(self.button(
                "paste-terminal",
                LucideIcon::ClipboardPaste,
                "Paste into terminal",
                |s, w, cx| s.paste_terminal(w, cx),
                cx,
            ))
            .child(self.hide_keyboard(cx))
    }

    fn hide_keyboard(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.button(
            "hide-terminal",
            LucideIcon::KeyboardOff,
            "Dismiss keyboard",
            |s, w, cx| s.set_tool(Tool::None, w, cx),
            cx,
        )
    }

    pub(super) fn keyboard(&self, height: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the same footprint across all layers, including in landscape.
        let h = ((height * 0.62 - px(28.)) / 5.).clamp(px(26.), px(46.));
        let [top, middle, bottom] = self.keyboard.rows();
        let controls = [
            Ctrl,
            Alt,
            Key::Layer(Layer::Symbols),
            Named("space"),
            Key::Layer(Layer::Functions),
            Named("enter"),
        ];
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .p(px(6.))
            .gap(px(4.))
            .child(
                self.key_row(QUICK, h, cx)
                    .child(
                        self.button(
                            "system-keyboard",
                            LucideIcon::Globe,
                            "Use system keyboard",
                            |s, w, cx| s.type_here(w, cx),
                            cx,
                        )
                        .h(h),
                    )
                    .child(self.hide_keyboard(cx).h(h)),
            )
            .child(self.key_row(top, h, cx))
            .child(
                self.key_row(middle, h, cx)
                    .when(self.keyboard.layer == Layer::Letters, |d| {
                        d.px(relative(0.05))
                    }),
            )
            .child(self.key_row(bottom, h, cx))
            .child(self.key_row(controls, h, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{Alt, Char, Ctrl, Key, Keyboard, Layer, Named, Shift, TermMode, terminal_bytes};

    fn type_keys(keys: &[Key], mode: TermMode) -> Vec<u8> {
        let mut keyboard = Keyboard::default();
        keys.iter()
            .filter_map(|key| keyboard.tap(*key))
            .flat_map(|stroke| terminal_bytes(&stroke, mode).unwrap())
            .collect()
    }

    #[test]
    fn shortcuts_latch_once_and_escape_goes_to_the_program() {
        assert_eq!(
            type_keys(
                &[
                    Ctrl,
                    Char('s'),
                    Char('s'),
                    Alt,
                    Char('m'),
                    Char('m'),
                    Named("escape")
                ],
                TermMode::empty()
            ),
            b"\x13s\x1bmm\x1b"
        );
        assert_eq!(
            type_keys(
                &[
                    Ctrl,
                    Ctrl,
                    Char('c'),
                    Ctrl,
                    Alt,
                    Char('c'),
                    Shift,
                    Named("tab"),
                    Ctrl,
                    Named("space")
                ],
                TermMode::empty()
            ),
            b"c\x1b\x03\x1b[Z\x00"
        );
    }

    #[test]
    fn changing_layers_preserves_modifiers_and_application_cursor_mode() {
        assert_eq!(
            type_keys(
                &[
                    Ctrl,
                    Key::Layer(Layer::Functions),
                    Named("f5"),
                    Named("up"),
                    Alt,
                    Named("left")
                ],
                TermMode::APP_CURSOR
            ),
            b"\x1b[15;5~\x1bOA\x1b[1;3D"
        );
    }

    #[test]
    fn every_printable_ascii_character_is_reachable() {
        let mut keyboard = Keyboard::default();
        let mut output = std::collections::BTreeSet::new();
        output.extend(type_keys(&[Named("space")], TermMode::empty()));
        for layer in [Layer::Letters, Layer::Symbols] {
            keyboard.layer = layer;
            for shift in [false, true] {
                keyboard.modifiers.shift = shift;
                for key in keyboard.rows().into_iter().flatten() {
                    if let Char(c) = key {
                        let mut k = Keyboard {
                            layer,
                            modifiers: keyboard.modifiers,
                        };
                        let bytes =
                            terminal_bytes(&k.tap(key).unwrap(), TermMode::empty()).unwrap();
                        assert_eq!(bytes, [c as u8]);
                        output.extend(bytes);
                    }
                }
            }
        }
        assert!(output.into_iter().eq(b' '..=b'~'));
    }
}

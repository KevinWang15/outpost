use alacritty_terminal::term::TermMode;
use gpui::{Keystroke,Pixels,ScrollDelta};

/// Shared one-based coordinates for SGR and legacy terminal mouse reports.
pub fn encode_mouse_sequence(
    mode: TermMode,
    code: u8,
    x: usize,
    y: usize,
    up: bool,
    flags: u8,
) -> Option<Vec<u8>> {
    if mode.contains(TermMode::SGR_MOUSE) {
        Some(
            format!(
                "\x1b[<{};{x};{y}{}",
                code + flags,
                if up { "m" } else { "M" }
            )
            .into_bytes(),
        )
    } else if x <= 223 && y <= 223 {
        Some(vec![
            27,
            91,
            77,
            32 + if up { 3 } else { code } + flags,
            32 + x as u8,
            32 + y as u8,
        ])
    } else {
        None
    }
}

pub fn accumulate_scroll_steps(
    remainder: &mut f32,
    delta: ScrollDelta,
    cell_height: Pixels,
) -> (usize, bool) {
    match delta {
        ScrollDelta::Lines(p) => {
            *remainder = 0.0;
            if p.y.abs() < 0.01 {
                return (0, true);
            }
            ((p.y.abs().ceil() as usize).clamp(1, 60), p.y > 0.0)
        }
        ScrollDelta::Pixels(p) => {
            let rows = f32::from(p.y) / f32::from(cell_height).max(1.0);
            if rows.abs() < 1e-4 {
                return (0, true);
            }
            if *remainder != 0.0 && remainder.signum() != rows.signum() {
                *remainder = 0.0;
            }
            *remainder += rows;
            let whole = remainder.trunc() as i32;
            *remainder -= whole as f32;
            ((whole.unsigned_abs() as usize).min(60), whole > 0)
        }
    }
}

/// Printable, unmodified text is committed by the platform input method.
pub fn encode(k: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = k.modifiers;
    if m.platform {
        return None;
    }
    let param = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let key = k.key.as_str();
    let data = match key {
        "enter" if m.shift || param > 1 && mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) => {
            format!("\x1b[13;{param}u")
        }
        "enter" => "\r".into(),
        "escape" => "\x1b".into(),
        "backspace" if m.alt => "\x1b\x7f".into(),
        "backspace" => "\x7f".into(),
        "tab" if m.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "up" | "down" | "right" | "left" | "home" | "end" | "f1" | "f2" | "f3" | "f4" => {
            let code = match key {
                "up" => "A",
                "down" => "B",
                "right" => "C",
                "left" => "D",
                "home" => "H",
                "end" => "F",
                "f1" => "P",
                "f2" => "Q",
                "f3" => "R",
                _ => "S",
            };
            if param != 1 {
                format!("\x1b[1;{param}{code}")
            } else if key.starts_with('f') || mode.contains(TermMode::APP_CURSOR) {
                format!("\x1bO{code}")
            } else {
                format!("\x1b[{code}")
            }
        }
        "insert" | "delete" | "pageup" | "pagedown" | "f5" | "f6" | "f7" | "f8" | "f9" | "f10"
        | "f11" | "f12" => {
            let n = match key {
                "insert" => 2,
                "delete" => 3,
                "pageup" => 5,
                "pagedown" => 6,
                "f5" => 15,
                "f6" => 17,
                "f7" => 18,
                "f8" => 19,
                "f9" => 20,
                "f10" => 21,
                "f11" => 23,
                _ => 24,
            };
            if param == 1 {
                format!("\x1b[{n}~")
            } else {
                format!("\x1b[{n};{param}~")
            }
        }
        _ if m.control => {
            let c = match key {
                "space" | "@" | "2" => 0,
                "?" | "8" => 127,
                "3" => 27,
                "4" => 28,
                "5" => 29,
                "6" => 30,
                "7" => 31,
                _ if key.len() == 1
                    && (b'@'..=b'_').contains(&key.as_bytes()[0].to_ascii_uppercase()) =>
                {
                    key.as_bytes()[0].to_ascii_uppercase() & 31
                }
                _ => return None,
            };
            return Some(if m.alt { vec![27, c] } else { vec![c] });
        }
        // Option is Meta in the Mac terminal. GPUI's key_char already includes
        // Option (e.g. ƒ), while key retains the layout's base key (f).
        #[cfg(target_os = "macos")]
        _ if m.alt && key.len() == 1 && key.is_ascii() => {
            let mut byte = key.as_bytes()[0];
            if m.shift {
                byte.make_ascii_uppercase();
            }
            return Some(vec![0x1b, byte]);
        }
        _ if m.alt => format!("\x1b{}", k.key_char.as_deref().unwrap_or(key)),
        _ => return None,
    };
    Some(data.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn input(key: &'static str, mode: TermMode) -> Option<Vec<u8>> {
        encode(&Keystroke::parse(key).unwrap(), mode)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn option_sends_meta_with_the_key_before_macos_translates_it() {
        for (chord, text, expected) in [
            ("alt-f", "ƒ", b"\x1bf"),
            ("alt-b", "∫", b"\x1bb"),
            ("alt-shift-f", "Ï", b"\x1bF"),
            ("alt-2", "™", b"\x1b2"),
        ] {
            let mut key = Keystroke::parse(chord).unwrap();
            key.key_char = Some(text.into());
            assert_eq!(
                encode(&key, TermMode::empty()).unwrap(),
                expected,
                "{chord}"
            );
        }
    }

    #[test]
    fn shell_controls_and_application_cursor_keys() {
        assert_eq!(input("ctrl-c", TermMode::empty()), Some(vec![3]));
        assert_eq!(input("up", TermMode::APP_CURSOR), Some(b"\x1bOA".to_vec()));
        assert_eq!(input("up", TermMode::empty()), Some(b"\x1b[A".to_vec()));
        assert_eq!(
            input("shift-enter", TermMode::empty()),
            Some(b"\x1b[13;2u".to_vec())
        );
        assert_eq!(input("a", TermMode::empty()), None);
    }
}

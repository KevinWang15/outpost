//! Terminal color palettes (Desktop dark theme + Headless/Web theme) and color resolution.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, Rgb};

/// Desktop terminal default background (`#0c0c0c`).
pub const BG: u32 = 0x0c0c0c;
/// Desktop terminal default foreground (`#e6e6e6`).
pub const FG: u32 = 0xe6e6e6;

const DESKTOP_ANSI: [u32; 16] = [
    0x262626, 0xf87171, 0x4ade80, 0xfacc15, 0x60a5fa, 0xc084fc, 0x22d3ee, 0xd4d4d4, 0x737373,
    0xfca5a5, 0x86efac, 0xfde68a, 0x93c5fd, 0xd8b4fe, 0x67e8f9, 0xfafafa,
];

/// Headless / Web terminal theme defaults (`shared/terminalTheme.ts`).
pub const HEADLESS_BG: u32 = 0x0f172a;
pub const HEADLESS_FG: u32 = 0xe2e8f0;
pub const HEADLESS_CURSOR: u32 = 0x93c5fd;

const HEADLESS_ANSI: [u32; 16] = [
    0x1e293b, 0xf87171, 0x4ade80, 0xfacc15, 0x60a5fa, 0xc084fc, 0x22d3ee, 0xe2e8f0, 0x64748b,
    0xfca5a5, 0x86efac, 0xfde68a, 0x93c5fd, 0xd8b4fe, 0x67e8f9, 0xf8fafc,
];

#[inline]
pub fn u32_to_rgb(v: u32) -> Rgb {
    Rgb { r: ((v >> 16) & 0xff) as u8, g: ((v >> 8) & 0xff) as u8, b: (v & 0xff) as u8 }
}

#[inline]
pub fn rgb_to_u32(c: Rgb) -> u32 {
    u32::from_be_bytes([0, c.r, c.g, c.b])
}

#[inline]
pub fn dim(v: u32) -> u32 {
    ((v >> 16) * 2 / 3) << 16 | (((v >> 8) & 255) * 2 / 3) << 8 | ((v & 255) * 2 / 3)
}

fn cube_or_gray(index: usize) -> u32 {
    const LEVELS: [u32; 6] = [0, 95, 135, 175, 215, 255];
    match index {
        16..232 => {
            let n = index - 16;
            LEVELS[n / 36] << 16 | LEVELS[n / 6 % 6] << 8 | LEVELS[n % 6]
        }
        232..=255 => ((8 + 10 * (index - 232)) as u32) * 0x010101,
        _ => FG,
    }
}

/// Resolve an indexed / named color using the Desktop dark theme.
pub fn indexed(index: usize) -> u32 {
    match index {
        0..16 => DESKTOP_ANSI[index],
        16..=255 => cube_or_gray(index),
        257 => BG,
        259..=266 => dim(DESKTOP_ANSI[index - 259]),
        268 => dim(FG),
        _ => FG,
    }
}

/// Resolve a cell color against terminal dynamic palette overrides (Desktop theme).
pub fn resolve(c: Color, overrides: &Colors) -> u32 {
    let index = match c {
        Color::Spec(rgb) => return rgb_to_u32(rgb),
        Color::Indexed(n) => n as usize,
        Color::Named(n) => n as usize,
    };
    overrides[index].map(rgb_to_u32).unwrap_or_else(|| indexed(index))
}

/// Resolve an indexed / named color using the Headless/Web theme (for OSC 4/10/11/12 queries).
pub fn headless_indexed(index: usize) -> u32 {
    match index {
        0..16 => HEADLESS_ANSI[index],
        16..=255 => cube_or_gray(index),
        256 => HEADLESS_FG,
        257 => HEADLESS_BG,
        258 => HEADLESS_CURSOR,
        259..=266 => dim(HEADLESS_ANSI[index - 259]),
        268 => dim(HEADLESS_FG),
        _ => HEADLESS_FG,
    }
}

/// Resolve a color index against terminal overrides for OSC 4/10/11/12 responses.
pub fn headless_resolve_index(index: usize, overrides: &Colors) -> Rgb {
    if index < 269
        && let Some(rgb) = overrides[index]
    {
        return rgb;
    }
    u32_to_rgb(headless_indexed(index))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::NamedColor;

    #[test]
    fn desktop_and_headless_palettes_resolve_expected_defaults() {
        let overrides = Colors::default();
        assert_eq!(resolve(Color::Named(NamedColor::Background), &overrides), BG);
        assert_eq!(resolve(Color::Named(NamedColor::Foreground), &overrides), FG);
        assert_eq!(headless_resolve_index(256, &overrides), u32_to_rgb(HEADLESS_FG));
        assert_eq!(headless_resolve_index(257, &overrides), u32_to_rgb(HEADLESS_BG));
        assert_eq!(headless_resolve_index(258, &overrides), u32_to_rgb(HEADLESS_CURSOR));
        assert_eq!(indexed(16), 0x000000);
        assert_eq!(indexed(231), 0xffffff);
        assert_eq!(indexed(232), 0x080808);
        assert_eq!(indexed(255), 0xeeeeee);
    }
}

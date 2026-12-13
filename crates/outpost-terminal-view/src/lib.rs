//! Output decoding and draw planning for native terminal clients. Building without
//! `paint` requires no window system, font library, or platform backend.
#[cfg(feature = "paint")]
mod box_glyphs;
#[cfg(feature = "paint")]
pub mod keys;
#[cfg(feature = "paint")]
pub mod paint;
pub mod search;
pub mod stream;
#[cfg(test)]
mod tests;

use alacritty_terminal::{
    index::{Line, Point as CellPoint},
    term::{RenderableContent, cell::Flags},
    vte::ansi::CursorShape,
};
use outpost_vt::colors;
use std::ops::{Range, RangeInclusive};

pub const SEARCH_MATCH_BG: u32 = 0x5c4616;
pub const SEARCH_ACTIVE_BG: u32 = 0xe09f1f;
pub const SEARCH_ACTIVE_FG: u32 = 0x0c0c0c;

/// Number of complete cells available to the PTY. Ignore transient empty
/// layouts during window creation, rotation and keyboard animation.
pub fn grid_size(columns: f32, rows: f32) -> Option<(u16, u16)> {
    use outpost_protocol::terminal::{MAX_TERMINAL_COLS, MAX_TERMINAL_ROWS, valid_terminal_size};
    if !columns.is_finite() || !rows.is_finite() {
        return None;
    }
    let cols = (columns as u16).min(MAX_TERMINAL_COLS);
    let rows = (rows as u16).min(MAX_TERMINAL_ROWS);
    valid_terminal_size(cols, rows).then_some((cols, rows))
}

/// Renderer-owned highlights. Never recolor program-supplied ANSI output.
#[derive(Clone, Copy, Debug)]
pub struct Highlights<'a> {
    pub matches: &'a [RangeInclusive<CellPoint>],
    pub active: Option<&'a RangeInclusive<CellPoint>>,
    pub palette: HighlightPalette,
}

#[derive(Clone, Copy, Debug)]
pub struct HighlightPalette {
    pub selection: u32,
    pub active: u32,
    pub other: u32,
}

pub const DESKTOP_HIGHLIGHTS: HighlightPalette = HighlightPalette {
    selection: 0x2b4c7e,
    active: SEARCH_ACTIVE_BG,
    other: SEARCH_MATCH_BG,
};

pub const NEUTRAL_HIGHLIGHTS: HighlightPalette = HighlightPalette {
    selection: 0x494949,
    active: 0xe6e6e6,
    other: 0x414141,
};

fn match_contains_cell(m: &RangeInclusive<CellPoint>, point: CellPoint, wide: bool) -> bool {
    let contains = |p: CellPoint| p >= *m.start() && p <= *m.end();
    contains(point) || (wide && contains(CellPoint::new(point.line, point.column + 1)))
}

fn is_batchable_ascii(c: char) -> bool {
    matches!(c, ' '..='~')
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct BgRun {
    pub line: i32,
    pub col: usize,
    pub width: usize,
    pub color: u32,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Ink {
    pub fg: u32,
    pub flags: Flags,
}

#[derive(Debug, PartialEq, Eq)]
pub struct GlyphRun {
    pub line: i32,
    pub col: usize,
    pub width: usize,
    pub cells: usize,
    pub isolated: bool,
    pub ink: Ink,
    pub text: String,
}

pub fn plan_draw_runs(
    view: RenderableContent<'_>,
    focused: bool,
    search_matches: &[RangeInclusive<CellPoint>],
    active_match: Option<&RangeInclusive<CellPoint>>,
    screen_lines: usize,
) -> (Vec<BgRun>, Vec<GlyphRun>) {
    plan_visible_runs(
        view,
        focused,
        Highlights {
            matches: search_matches,
            active: active_match,
            palette: DESKTOP_HIGHLIGHTS,
        },
        0..screen_lines as i32,
        0..usize::MAX,
    )
}

/// Clip before shaping, so a phone panning across a wide PTY only builds
/// runs for the visible cells. Keep the original grid coordinates.
fn plan_visible_runs(
    view: RenderableContent<'_>,
    focused: bool,
    Highlights {
        matches: search_matches,
        active: active_match,
        palette,
    }: Highlights<'_>,
    rows: Range<i32>,
    columns: Range<usize>,
) -> (Vec<BgRun>, Vec<GlyphRun>) {
    let cursor = view.cursor.point;
    let block_cursor = focused && view.cursor.shape == CursorShape::Block;
    let mut bgs = Vec::new();
    let mut glyphs = Vec::new();
    let mut pending_bg: Option<BgRun> = None;
    let mut pending_glyph: Option<GlyphRun> = None;

    let visible_top = Line(rows.start - view.display_offset as i32);
    let visible_bottom = Line(rows.end - 1 - view.display_offset as i32);
    let visible_matches = if search_matches.is_empty() {
        &[][..]
    } else {
        let lo = search_matches.partition_point(|m| m.end().line < visible_top);
        let hi = search_matches.partition_point(|m| m.start().line <= visible_bottom);
        &search_matches[lo.min(hi)..hi]
    };
    let mut match_cursor = 0usize;

    let push_bg = |pending: &mut Option<BgRun>, out: &mut Vec<BgRun>, row, col, width, color| {
        if color == colors::BG {
            if let Some(r) = pending.take() {
                out.push(r);
            }
            return;
        }
        if let Some(r) = pending.as_mut()
            && r.line == row
            && r.col + r.width == col
            && r.color == color
        {
            r.width += width;
            return;
        }
        if let Some(r) = pending.take() {
            out.push(r);
        }
        *pending = Some(BgRun {
            line: row,
            col,
            width,
            color,
        });
    };

    let flush_glyph = |pending: &mut Option<GlyphRun>, out: &mut Vec<GlyphRun>| {
        let Some(mut run) = pending.take() else {
            return;
        };
        if !run
            .ink
            .flags
            .intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
        {
            if !run.isolated {
                let trimmed = run.text.trim_end_matches(' ').len();
                if trimmed == 0 {
                    return;
                }
                run.text.truncate(trimmed);
                run.width = trimmed;
                run.cells = trimmed;
            } else if run.text.trim().is_empty() {
                return;
            }
        }
        out.push(run);
    };

    for item in view.display_iter {
        let cell = item.cell;
        let row = item.point.line.0 + view.display_offset as i32;
        if row >= rows.end {
            break;
        }
        let col = item.point.column.0;
        let wide = cell.flags.contains(Flags::WIDE_CHAR);
        // A wide character can start just left of the viewport.
        if row < rows.start || col >= columns.end || col + usize::from(wide) < columns.start {
            continue;
        }
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        let mut fg = colors::resolve(cell.fg, view.colors);
        let mut bg = colors::resolve(cell.bg, view.colors);
        if cell.flags.contains(Flags::DIM) {
            fg = colors::dim(fg)
        }
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg)
        }
        let selected = view.selection.is_some_and(|s| {
            s.contains(item.point)
                || (wide && s.contains(CellPoint::new(item.point.line, item.point.column + 1)))
        });
        while match_cursor < visible_matches.len()
            && *visible_matches[match_cursor].end() < item.point
        {
            match_cursor += 1;
        }
        let in_search_match = visible_matches
            .get(match_cursor)
            .is_some_and(|m| match_contains_cell(m, item.point, wide))
            || (wide
                && visible_matches
                    .get(match_cursor + 1)
                    .is_some_and(|m| match_contains_cell(m, item.point, wide)));
        let in_active_match =
            active_match.is_some_and(|m| match_contains_cell(m, item.point, wide));
        if selected {
            bg = palette.selection;
            if cell.flags.contains(Flags::INVERSE) {
                fg = colors::FG;
            }
        } else if in_active_match {
            bg = palette.active;
            fg = SEARCH_ACTIVE_FG;
        } else if in_search_match {
            bg = palette.other;
            if cell.flags.contains(Flags::INVERSE) || fg == bg {
                fg = colors::FG;
            }
        }
        if block_cursor && item.point == cursor {
            fg = colors::BG;
            bg = colors::FG;
        }
        let width = if wide { 2 } else { 1 };
        push_bg(&mut pending_bg, &mut bgs, row, col, width, bg);

        let flags =
            cell.flags & (Flags::BOLD | Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
        let ink = Ink { fg, flags };
        let decorated = flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
        let hidden = cell.flags.contains(Flags::HIDDEN);
        let ch = if hidden { ' ' } else { cell.c };
        let has_zerowidth = !hidden && cell.zerowidth().is_some();
        // Fallback fonts, combining clusters, and wide glyphs have independent advances and
        // must be anchored to their own grid cell so following columns never drift.
        let isolated = width == 2 || has_zerowidth || !is_batchable_ascii(ch);
        if isolated {
            flush_glyph(&mut pending_glyph, &mut glyphs);
            let mut text = String::new();
            if hidden {
                for _ in 0..width {
                    text.push(' ');
                }
            } else {
                text.push(ch);
                if let Some(extra) = cell.zerowidth() {
                    text.extend(extra.iter().copied());
                }
            }
            if decorated || !text.trim().is_empty() {
                glyphs.push(GlyphRun {
                    line: row,
                    col,
                    width,
                    cells: if hidden { width } else { 1 },
                    isolated: !hidden,
                    ink,
                    text,
                });
            }
            continue;
        }
        if let Some(r) = pending_glyph.as_mut()
            && r.line == row
            && r.col + r.width == col
            && r.ink == ink
        {
            r.width += 1;
            r.cells += 1;
            r.text.push(ch);
        } else {
            flush_glyph(&mut pending_glyph, &mut glyphs);
            if ch != ' ' || decorated {
                let mut text = String::new();
                text.push(ch);
                pending_glyph = Some(GlyphRun {
                    line: row,
                    col,
                    width: 1,
                    cells: 1,
                    isolated: false,
                    ink,
                    text,
                });
            }
        }
    }
    if let Some(r) = pending_bg {
        bgs.push(r);
    }
    flush_glyph(&mut pending_glyph, &mut glyphs);
    (bgs, glyphs)
}

//! Clean engine-neutral Checkpoint v1 capture and restore.
//!
//! Captures the complete state of an `alacritty_terminal::Term` (normal scrollback, normal screen,
//! alternate screen, SGR attributes, 256/RGB/underline colors, OSC 8 hyperlinks & OSC 7502 inline
//! image tiles, wrapped lines, wide & combining chars, cursor & pending wrap, saved cursor,
//! scroll region, tab stops, DEC modes, palette overrides, title stack, charsets, cursor style,
//! and Kitty keyboard stack) as sanitized VT redraw chunks (`<= 64 KiB`).
//!
//! Both `alacritty_terminal` (Desktop) and browser `xterm.js` consume the exact same stream
//! natively without xterm 6.0 packed-cell bitfields or private `_core` mutation.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Cursor, Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color, CursorShape, CursorStyle, KeyboardModes, NamedColor, Processor,
    StandardCharset, Timeout,
};
use outpost_protocol::osc::INLINE_IMAGE_TILE_PREFIX;
use outpost_protocol::terminal::{
    valid_terminal_size, Checkpoint, CheckpointBuffer, CHECKPOINT_VERSION,
    MAX_CHECKPOINT_CHUNK_BYTES,
};
use std::fmt::Write as _;

/// Soft chunk flush threshold well below `MAX_CHECKPOINT_CHUNK_BYTES` so every chunk ends cleanly
/// at a cell/row boundary and stays strictly under 64 KiB.
const TARGET_CHUNK_BYTES: usize = 32 * 1024;

const SGR_FLAGS_MASK: Flags = Flags::from_bits_truncate(
    Flags::BOLD.bits()
        | Flags::DIM.bits()
        | Flags::ITALIC.bits()
        | Flags::ALL_UNDERLINES.bits()
        | Flags::INVERSE.bits()
        | Flags::HIDDEN.bits()
        | Flags::STRIKEOUT.bits(),
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SgrState {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline_color: Option<Color>,
}

impl Default for SgrState {
    fn default() -> Self {
        Self {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
            underline_color: None,
        }
    }
}

impl SgrState {
    fn from_cell(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags & SGR_FLAGS_MASK,
            underline_color: cell.underline_color(),
        }
    }

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LinkState(Option<(Option<String>, String)>);

impl LinkState {
    fn from_cell(cell: &Cell) -> Self {
        let Some(link) = cell.hyperlink() else {
            return Self(None);
        };
        let uri = sanitize_osc_text(link.uri());
        if uri.is_empty() {
            return Self(None);
        }
        let id = sanitize_osc8_id(link.id());
        Self(Some(((!id.is_empty()).then_some(id), uri)))
    }
}

fn sanitize_osc_text(s: &str) -> String {
    s.chars().filter(|&c| !c.is_control()).collect()
}

fn sanitize_osc8_id(s: &str) -> String {
    s.chars().filter(|&c| !c.is_control() && c != ';' && c != ':').collect()
}

#[inline]
fn sanitize_cell_char(c: char) -> char {
    if c.is_control() { ' ' } else { c }
}

fn is_default_blank(cell: &Cell) -> bool {
    (cell.c == ' ' || cell.c == '\t')
        && cell.fg == Color::Named(NamedColor::Foreground)
        && cell.bg == Color::Named(NamedColor::Background)
        && (cell.flags - Flags::WRAPLINE).is_empty()
        && cell.extra.as_ref().is_none_or(|_| {
            cell.zerowidth().is_none_or(<[char]>::is_empty)
                && cell.underline_color().is_none()
                && cell.hyperlink().is_none()
        })
}

fn is_plain_bg_space(cell: &Cell, bg: Color) -> bool {
    (cell.c == ' ' || cell.c == '\t')
        && cell.fg == Color::Named(NamedColor::Foreground)
        && cell.bg == bg
        && (cell.flags - Flags::WRAPLINE).is_empty()
        && cell.zerowidth().is_none_or(<[char]>::is_empty)
        && cell.underline_color().is_none()
        && cell.hyperlink().is_none()
}

fn push_fg_sgr(params: &mut Vec<String>, color: Color) {
    match color {
        Color::Named(NamedColor::Foreground) => params.push("39".into()),
        Color::Named(n) => {
            let idx = n as usize;
            if idx < 8 {
                params.push((30 + idx).to_string());
            } else if idx < 16 {
                params.push((90 + idx - 8).to_string());
            } else {
                params.push("39".into());
            }
        }
        Color::Indexed(n) => params.push(format!("38;5;{n}")),
        Color::Spec(rgb) => params.push(format!("38;2;{};{};{}", rgb.r, rgb.g, rgb.b)),
    }
}

fn push_bg_sgr(params: &mut Vec<String>, color: Color) {
    match color {
        Color::Named(NamedColor::Background) => params.push("49".into()),
        Color::Named(n) => {
            let idx = n as usize;
            if idx < 8 {
                params.push((40 + idx).to_string());
            } else if idx < 16 {
                params.push((100 + idx - 8).to_string());
            } else {
                params.push("49".into());
            }
        }
        Color::Indexed(n) => params.push(format!("48;5;{n}")),
        Color::Spec(rgb) => params.push(format!("48;2;{};{};{}", rgb.r, rgb.g, rgb.b)),
    }
}

fn push_underline_color_sgr(params: &mut Vec<String>, color: Option<Color>) {
    match color {
        None => params.push("59".into()),
        Some(Color::Indexed(n)) => params.push(format!("58:5:{n}")),
        Some(Color::Spec(rgb)) => params.push(format!("58:2::{}:{}:{}", rgb.r, rgb.g, rgb.b)),
        Some(Color::Named(n)) => {
            let idx = n as usize;
            if idx < 16 {
                params.push(format!("58:5:{idx}"));
            } else {
                params.push("59".into());
            }
        }
    }
}

fn emit_sgr_diff(out: &mut String, cur: &mut SgrState, target: SgrState) {
    if *cur == target {
        return;
    }
    if target.is_default() {
        out.push_str("\x1b[0m");
        *cur = target;
        return;
    }
    let mut params: Vec<String> = Vec::new();
    let cur_bold = cur.flags.contains(Flags::BOLD);
    let tgt_bold = target.flags.contains(Flags::BOLD);
    let cur_dim = cur.flags.contains(Flags::DIM);
    let tgt_dim = target.flags.contains(Flags::DIM);
    if (cur_bold && !tgt_bold) || (cur_dim && !tgt_dim) {
        // SGR 22 cancels both bold and dim across all terminals (avoid SGR 21 which means
        // double-underline in xterm.js).
        params.push("22".into());
        if tgt_bold {
            params.push("1".into());
        }
        if tgt_dim {
            params.push("2".into());
        }
    } else {
        if !cur_bold && tgt_bold {
            params.push("1".into());
        }
        if !cur_dim && tgt_dim {
            params.push("2".into());
        }
    }

    for (flag, on, off) in [
        (Flags::ITALIC, "3", "23"),
        (Flags::INVERSE, "7", "27"),
        (Flags::HIDDEN, "8", "28"),
        (Flags::STRIKEOUT, "9", "29"),
    ] {
        let was = cur.flags.contains(flag);
        let now = target.flags.contains(flag);
        if was != now {
            params.push((if now { on } else { off }).into());
        }
    }

    let cur_ul = cur.flags & Flags::ALL_UNDERLINES;
    let tgt_ul = target.flags & Flags::ALL_UNDERLINES;
    if cur_ul != tgt_ul {
        if tgt_ul.is_empty() {
            params.push("24".into());
        } else if tgt_ul.contains(Flags::DOUBLE_UNDERLINE) {
            params.push("4:2".into());
        } else if tgt_ul.contains(Flags::UNDERCURL) {
            params.push("4:3".into());
        } else if tgt_ul.contains(Flags::DOTTED_UNDERLINE) {
            params.push("4:4".into());
        } else if tgt_ul.contains(Flags::DASHED_UNDERLINE) {
            params.push("4:5".into());
        } else {
            params.push("4".into());
        }
    }

    if cur.fg != target.fg {
        push_fg_sgr(&mut params, target.fg);
    }
    if cur.bg != target.bg {
        push_bg_sgr(&mut params, target.bg);
    }
    if cur.underline_color != target.underline_color {
        push_underline_color_sgr(&mut params, target.underline_color);
    }

    if !params.is_empty() {
        out.push_str("\x1b[");
        for (i, p) in params.iter().enumerate() {
            if i > 0 {
                out.push(';');
            }
            out.push_str(p);
        }
        out.push('m');
    }
    *cur = target;
}

fn emit_full_sgr(out: &mut String, target: SgrState) {
    let mut cur = SgrState::default();
    out.push_str("\x1b[0m");
    emit_sgr_diff(out, &mut cur, target);
}

fn emit_link_diff(out: &mut String, cur: &mut LinkState, target: &LinkState) {
    if cur == target {
        return;
    }
    match &target.0 {
        None => out.push_str("\x1b]8;;\x1b\\"),
        Some((Some(id), uri)) => {
            let _ = write!(out, "\x1b]8;id={id};{uri}\x1b\\");
        }
        Some((None, uri)) => {
            let _ = write!(out, "\x1b]8;;{uri}\x1b\\");
        }
    }
    *cur = target.clone();
}

fn emit_link_absolute(out: &mut String, target: &LinkState) {
    match &target.0 {
        None => out.push_str("\x1b]8;;\x1b\\"),
        Some((Some(id), uri)) => {
            let _ = write!(out, "\x1b]8;id={id};{uri}\x1b\\");
        }
        Some((None, uri)) => {
            let _ = write!(out, "\x1b]8;;{uri}\x1b\\");
        }
    }
}

fn emit_charsets(out: &mut String, cursor: &Cursor<Cell>, active: CharsetIndex) {
    const DESIGNATORS: [(CharsetIndex, char); 4] = [
        (CharsetIndex::G0, '('),
        (CharsetIndex::G1, ')'),
        (CharsetIndex::G2, '*'),
        (CharsetIndex::G3, '+'),
    ];
    for (idx, designator) in DESIGNATORS {
        let code = match cursor.charsets[idx] {
            StandardCharset::Ascii => 'B',
            StandardCharset::SpecialCharacterAndLineDrawing => '0',
        };
        let _ = write!(out, "\x1b{designator}{code}");
    }
    match active {
        CharsetIndex::G0 => out.push('\x0f'),
        CharsetIndex::G1 => out.push('\x0e'),
        CharsetIndex::G2 | CharsetIndex::G3 => out.push('\x0f'),
    }
}

fn emit_reset_charsets(out: &mut String) {
    out.push_str("\x1b(B\x1b)B\x1b*B\x1b+B\x0f");
}

fn emit_keyboard_mode_stack(out: &mut String, stack: &[KeyboardModes], active_bits: u8) {
    for &entry in stack {
        let _ = write!(out, "\x1b[>{}u", entry.bits());
    }
    let top_bits = stack.last().copied().unwrap_or(KeyboardModes::NO_MODE).bits();
    if top_bits != active_bits {
        let _ = write!(out, "\x1b[={active_bits};1u");
    }
}

fn emit_tab_stops(out: &mut String, tabs: &[usize], cols: usize) {
    out.push_str("\x1b[3g");
    for &col in tabs {
        if col < cols {
            let _ = write!(out, "\x1b[1;{}H\x1bH", col + 1);
        }
    }
}

fn emit_cell_glyph(out: &mut String, cell: &Cell) {
    out.push(sanitize_cell_char(cell.c));
    if let Some(zw) = cell.zerowidth() {
        for &c in zw {
            if !c.is_control() {
                out.push(c);
            }
        }
    }
}

/// Position the cursor at `cursor.point`, reproducing `cursor.input_needs_wrap == true`
/// without mutating the cell on the right margin, then apply `cursor.template` and `charsets`.
/// Assumes `LINE_WRAP` is ON, `INSERT` is OFF, and charsets are currently ASCII (`G0`).
fn emit_cursor_restore(
    out: &mut String,
    grid: &Grid<Cell>,
    cursor: &Cursor<Cell>,
    active_charset: CharsetIndex,
    origin_top: Option<i32>,
) {
    let cols = grid.columns();
    let rows = grid.screen_lines();
    let line = cursor.point.line.0.clamp(0, rows.saturating_sub(1) as i32);
    let col = cursor.point.column.0.min(cols.saturating_sub(1));
    let cup_row = match origin_top {
        Some(top) => (line - top).max(0) + 1,
        None => line + 1,
    };

    if cursor.input_needs_wrap && cols >= 1 && col == cols - 1 {
        let row = &grid[Line(line)];
        let is_wide_end = cols >= 2
            && row[Column(cols - 1)].flags.contains(Flags::WIDE_CHAR_SPACER)
            && row[Column(cols - 2)].flags.contains(Flags::WIDE_CHAR);
        let target_col = if is_wide_end { cols - 2 } else { cols - 1 };
        let cell = &row[Column(target_col)];
        let _ = write!(out, "\x1b[{cup_row};{}H", target_col + 1);
        emit_full_sgr(out, SgrState::from_cell(cell));
        emit_link_absolute(out, &LinkState::from_cell(cell));
        emit_cell_glyph(out, cell);
    } else {
        let _ = write!(out, "\x1b[{cup_row};{}H", col + 1);
    }

    // Apply cursor template SGR, hyperlink, and charsets without moving the cursor.
    emit_full_sgr(out, SgrState::from_cell(&cursor.template));
    emit_link_absolute(out, &LinkState::from_cell(&cursor.template));
    emit_charsets(out, cursor, active_charset);
}

fn emit_grid_rows(
    grid: &Grid<Cell>,
    max_history: usize,
    buffer: CheckpointBuffer,
    mut buf: String,
    out_parts: &mut Vec<Checkpoint>,
) -> String {
    let cols = grid.columns();
    let rows = grid.screen_lines();
    if cols == 0 || rows == 0 {
        return buf;
    }
    let history = grid.history_size().min(max_history);
    let start_line = -(history as i32);
    let end_line = rows as i32 - 1;

    // When there is no scrollback, skip trailing completely blank rows so empty buffers emit zero
    // redraw bytes. When scrollback exists, every row through `rows - 1` must be emitted so the
    // exact scrollback count is pushed above the viewport.
    let last_line = if history > 0 {
        Some(end_line)
    } else {
        let mut found = None;
        for line_idx in (0..=end_line).rev() {
            let row = &grid[Line(line_idx)];
            let prev_wraps = line_idx > 0
                && grid[Line(line_idx - 1)][Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            let non_empty = prev_wraps || (0..cols).any(|c| !is_default_blank(&row[Column(c)]));
            if non_empty {
                found = Some(line_idx);
                break;
            }
        }
        found
    };

    let Some(last_line) = last_line else {
        return buf;
    };

    let mut cur_sgr = SgrState::default();
    let mut cur_link = LinkState::default();
    let mut prev_wrapped = false;

    for line_idx in start_line..=last_line {
        let row = &grid[Line(line_idx)];
        let has_next = line_idx < last_line;
        let row_wraps = has_next && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
        let leading_wide_wrap = row_wraps
            && row[Column(cols - 1)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            && grid[Line(line_idx + 1)][Column(0)].flags.contains(Flags::WIDE_CHAR);

        let emit_cols = if leading_wide_wrap {
            cols - 1
        } else if row_wraps {
            cols
        } else {
            let mut end = cols;
            while end > 0 && is_default_blank(&row[Column(end - 1)]) {
                end -= 1;
            }
            if prev_wrapped && end == 0 { 1 } else { end }
        };

        let mut col = 0;
        while col < emit_cols {
            let cell = &row[Column(col)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                col += 1;
                continue;
            }

            let must_print_here = col == 0 && prev_wrapped;

            // Optimization: trailing uniform non-default-bg blank run to end of non-wrapped row.
            if !row_wraps
                && !must_print_here
                && cell.bg != Color::Named(NamedColor::Background)
                && is_plain_bg_space(cell, cell.bg)
                && (col..cols).all(|c| is_plain_bg_space(&row[Column(c)], cell.bg))
            {
                emit_link_diff(&mut buf, &mut cur_link, &LinkState::default());
                emit_sgr_diff(
                    &mut buf,
                    &mut cur_sgr,
                    SgrState { bg: cell.bg, ..SgrState::default() },
                );
                buf.push_str("\x1b[K");
                break;
            }

            // Optimization: run of truly default blank cells (using CSI n C when >= 5 cells).
            if !must_print_here && is_default_blank(cell) {
                let mut run = 1;
                while col + run < emit_cols && is_default_blank(&row[Column(col + run)]) {
                    run += 1;
                }
                let reaches_wrap_end = row_wraps && !leading_wide_wrap && col + run == cols;
                let skip = if reaches_wrap_end { run - 1 } else { run };
                if skip >= 5 {
                    let _ = write!(buf, "\x1b[{skip}C");
                } else if skip > 0 {
                    emit_link_diff(&mut buf, &mut cur_link, &LinkState::default());
                    emit_sgr_diff(&mut buf, &mut cur_sgr, SgrState::default());
                    for _ in 0..skip {
                        buf.push(' ');
                    }
                }
                if reaches_wrap_end {
                    emit_link_diff(&mut buf, &mut cur_link, &LinkState::default());
                    emit_sgr_diff(&mut buf, &mut cur_sgr, SgrState::default());
                    buf.push(' ');
                }
                col += run;
                continue;
            }

            let target_sgr = SgrState::from_cell(cell);
            let target_link = LinkState::from_cell(cell);
            emit_sgr_diff(&mut buf, &mut cur_sgr, target_sgr);
            emit_link_diff(&mut buf, &mut cur_link, &target_link);
            emit_cell_glyph(&mut buf, cell);

            if cell.flags.contains(Flags::WIDE_CHAR) && col + 1 < emit_cols {
                col += 2;
            } else {
                col += 1;
            }

            if buf.len() >= TARGET_CHUNK_BYTES {
                out_parts.push(Checkpoint::Data { buffer, data: std::mem::take(&mut buf) });
            }
        }

        if has_next {
            if row_wraps {
                prev_wrapped = true;
            } else {
                // Reset SGR & hyperlink before CRLF so scrolling never bleeds BCE background or
                // hyperlinks into newly created lines.
                emit_link_diff(&mut buf, &mut cur_link, &LinkState::default());
                emit_sgr_diff(&mut buf, &mut cur_sgr, SgrState::default());
                buf.push_str("\r\n");
                prev_wrapped = false;
            }
        }

        if buf.len() >= TARGET_CHUNK_BYTES {
            out_parts.push(Checkpoint::Data { buffer, data: std::mem::take(&mut buf) });
        }
    }

    // Close any open link / SGR cleanly at end of buffer redraw.
    emit_link_diff(&mut buf, &mut cur_link, &LinkState::default());
    emit_sgr_diff(&mut buf, &mut cur_sgr, SgrState::default());
    buf
}

fn emit_cursor_style(out: &mut String, style: Option<CursorStyle>) {
    let Some(style) = style else {
        return;
    };
    let ps = match (style.shape, style.blinking) {
        (CursorShape::Block, true) => 1,
        (CursorShape::Block, false) => 2,
        (CursorShape::Underline, true) => 3,
        (CursorShape::Underline, false) => 4,
        (CursorShape::Beam, true) => 5,
        (CursorShape::Beam, false) => 6,
        (CursorShape::HollowBlock | CursorShape::Hidden, true) => 1,
        (CursorShape::HollowBlock | CursorShape::Hidden, false) => 2,
    };
    let _ = write!(out, "\x1b[{ps} q");
}

fn emit_palette(out: &mut String, term_colors: &alacritty_terminal::term::color::Colors) {
    for index in 0..=258 {
        if let Some(rgb) = term_colors[index] {
            if index < 256 {
                let _ = write!(
                    out,
                    "\x1b]4;{index};rgb:{:02x}/{:02x}/{:02x}\x1b\\",
                    rgb.r, rgb.g, rgb.b
                );
            } else {
                let code = index - 256 + 10;
                let _ = write!(
                    out,
                    "\x1b]{code};rgb:{:02x}/{:02x}/{:02x}\x1b\\",
                    rgb.r, rgb.g, rgb.b
                );
            }
        }
    }
}

fn emit_titles(out: &mut String, title: Option<&str>, stack: &[Option<String>]) {
    for entry in stack {
        if let Some(t) = entry {
            let clean = sanitize_osc_text(t);
            let _ = write!(out, "\x1b]2;{clean}\x1b\\");
        }
        out.push_str("\x1b[22;2t");
    }
    if let Some(t) = title {
        let clean = sanitize_osc_text(t);
        let _ = write!(out, "\x1b]2;{clean}\x1b\\");
    }
}

fn emit_modes_before_cursor(out: &mut String, mode: TermMode) {
    if mode.contains(TermMode::SHOW_CURSOR) {
        out.push_str("\x1b[?25h");
    } else {
        out.push_str("\x1b[?25l");
    }
    if mode.contains(TermMode::APP_CURSOR) {
        out.push_str("\x1b[?1h");
    }
    if mode.contains(TermMode::APP_KEYPAD) {
        out.push_str("\x1b=");
    }
    if mode.contains(TermMode::BRACKETED_PASTE) {
        out.push_str("\x1b[?2004h");
    }
    if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
        out.push_str("\x1b[20h");
    }
    if mode.contains(TermMode::FOCUS_IN_OUT) {
        out.push_str("\x1b[?1004h");
    }
    if !mode.contains(TermMode::ALTERNATE_SCROLL) {
        out.push_str("\x1b[?1007l");
    }
    if !mode.contains(TermMode::URGENCY_HINTS) {
        out.push_str("\x1b[?1042l");
    }
    // Mutually exclusive mouse protocols.
    if mode.contains(TermMode::MOUSE_MOTION) {
        out.push_str("\x1b[?1003h");
    } else if mode.contains(TermMode::MOUSE_DRAG) {
        out.push_str("\x1b[?1002h");
    } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
        out.push_str("\x1b[?1000h");
    }
    // Mutually exclusive mouse encodings.
    if mode.contains(TermMode::SGR_MOUSE) {
        out.push_str("\x1b[?1006h");
    } else if mode.contains(TermMode::UTF8_MOUSE) {
        out.push_str("\x1b[?1005h");
    }
    if mode.contains(TermMode::ORIGIN) {
        out.push_str("\x1b[?6h");
    }
}

fn emit_modes_after_cursor(out: &mut String, mode: TermMode) {
    if !mode.contains(TermMode::LINE_WRAP) {
        out.push_str("\x1b[?7l");
    }
    if mode.contains(TermMode::INSERT) {
        out.push_str("\x1b[4h");
    }
}

fn active_kitty_bits(mode: TermMode) -> u8 {
    let mut bits = 0u8;
    if mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
        bits |= KeyboardModes::DISAMBIGUATE_ESC_CODES.bits();
    }
    if mode.contains(TermMode::REPORT_EVENT_TYPES) {
        bits |= KeyboardModes::REPORT_EVENT_TYPES.bits();
    }
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) {
        bits |= KeyboardModes::REPORT_ALTERNATE_KEYS.bits();
    }
    if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        bits |= KeyboardModes::REPORT_ALL_KEYS_AS_ESC.bits();
    }
    if mode.contains(TermMode::REPORT_ASSOCIATED_TEXT) {
        bits |= KeyboardModes::REPORT_ASSOCIATED_TEXT.bits();
    }
    bits
}

/// Capture an atomic Checkpoint v1 sequence from `term`, retaining at most `max_scrollback`
/// history rows from the normal buffer.
pub fn capture_checkpoint<E>(term: &Term<E>, max_scrollback: usize) -> Vec<Checkpoint> {
    capture_window(term, max_scrollback, max_scrollback)
}

pub(crate) fn capture_window<E>(term: &Term<E>, retention: usize, window: usize) -> Vec<Checkpoint> {
    let cols = term.columns() as u16;
    let rows = term.screen_lines() as u16;
    let mode = *term.mode();
    let alt_screen = mode.contains(TermMode::ALT_SCREEN);
    let title = term.title().map(sanitize_osc_text).filter(|s| !s.is_empty());

    let (normal_grid, alt_grid) = if alt_screen {
        (term.inactive_grid(), Some(term.grid()))
    } else {
        (term.grid(), None)
    };
    let available = normal_grid.history_size().min(retention);
    let max_scrollback = available.min(window);
    let mut parts = Vec::new();
    parts.push(Checkpoint::Begin {
        version: CHECKPOINT_VERSION,
        cols,
        rows,
        alt_screen,
        title,
        earlier_rows: (available > max_scrollback).then_some((available - max_scrollback) as u32),
    });

    let tabs = term.tab_stops();

    // 1. Normal buffer rows.
    let mut normal_tail =
        emit_grid_rows(normal_grid, max_scrollback, CheckpointBuffer::Normal, String::new(), &mut parts);

    if let Some(alt_grid) = alt_grid {
        // Restore normal buffer's tab stops, keyboard mode stack, and cursor BEFORE entering
        // alternate screen so `CSI ? 1049 h` preserves normal's cursor & stacks on exit.
        emit_tab_stops(&mut normal_tail, &tabs, usize::from(cols));
        let normal_kb = term.inactive_keyboard_mode_stack();
        let normal_kb_bits = normal_kb.last().copied().unwrap_or(KeyboardModes::NO_MODE).bits();
        emit_keyboard_mode_stack(&mut normal_tail, normal_kb, normal_kb_bits);
        emit_cursor_restore(
            &mut normal_tail,
            normal_grid,
            &normal_grid.cursor,
            CharsetIndex::G0,
            None,
        );
        if !normal_tail.is_empty() {
            parts.push(Checkpoint::Data { buffer: CheckpointBuffer::Normal, data: normal_tail });
        }

        // 2. Enter alternate screen cleanly, reset drawing state, and emit alt grid rows.
        let mut alt_buf = String::from("\x1b[?1049h\x1b[0m\x1b]8;;\x1b\\");
        emit_reset_charsets(&mut alt_buf);
        alt_buf.push_str("\x1b[1;1H");
        let alt_tail = emit_grid_rows(alt_grid, 0, CheckpointBuffer::Alternate, alt_buf, &mut parts);
        if !alt_tail.is_empty() {
            parts.push(Checkpoint::Data { buffer: CheckpointBuffer::Alternate, data: alt_tail });
        }
    } else if !normal_tail.is_empty() {
        parts.push(Checkpoint::Data { buffer: CheckpointBuffer::Normal, data: normal_tail });
    }

    // 3. Footer: tab stops, scroll region, saved cursor, palette, title stack, keyboard stack,
    // cursor style, modes, active cursor (incl. pending wrap, template, charsets), LINE_WRAP/INSERT.
    let active_grid = term.grid();
    let region = term.scroll_region();
    let mut footer = String::from("\x1b[?6l\x1b[4l\x1b[?7h");
    emit_reset_charsets(&mut footer);
    emit_tab_stops(&mut footer, &tabs, usize::from(cols));

    let top = (region.start.0 + 1).clamp(1, i32::from(rows));
    let bottom = region.end.0.clamp(top, i32::from(rows));
    let _ = write!(footer, "\x1b[{top};{bottom}r");

    // Restore active grid's saved cursor (`ESC 7`) while ORIGIN is off.
    let saved = &active_grid.saved_cursor;
    let saved_line = saved.point.line.0.clamp(0, i32::from(rows) - 1);
    let saved_col = saved.point.column.0.min(usize::from(cols) - 1);
    let _ = write!(footer, "\x1b[{};{}H", saved_line + 1, saved_col + 1);
    emit_full_sgr(&mut footer, SgrState::from_cell(&saved.template));
    emit_link_absolute(&mut footer, &LinkState::from_cell(&saved.template));
    emit_charsets(&mut footer, saved, term.active_charset());
    footer.push_str("\x1b7");

    // Reset drawing state before palette/titles/cursor restore.
    footer.push_str("\x1b[0m\x1b]8;;\x1b\\");
    emit_reset_charsets(&mut footer);
    emit_palette(&mut footer, term.colors());
    emit_titles(&mut footer, term.title(), term.title_stack());
    emit_keyboard_mode_stack(&mut footer, term.keyboard_mode_stack(), active_kitty_bits(mode));
    emit_cursor_style(&mut footer, term.explicit_cursor_style());
    emit_modes_before_cursor(&mut footer, mode);

    let origin_top = mode.contains(TermMode::ORIGIN).then_some(region.start.0);
    emit_cursor_restore(
        &mut footer,
        active_grid,
        &active_grid.cursor,
        term.active_charset(),
        origin_top,
    );
    emit_modes_after_cursor(&mut footer, mode);

    parts.push(Checkpoint::End { footer });
    parts
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointError {
    UnsupportedVersion(u8),
    InvalidGeometry { cols: u16, rows: u16 },
    UnexpectedPhase(&'static str),
    ChunkTooLarge(usize),
}

impl std::fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(v) => write!(f, "Unsupported checkpoint version {v}."),
            Self::InvalidGeometry { cols, rows } => {
                write!(f, "Invalid checkpoint geometry {cols}x{rows}.")
            }
            Self::UnexpectedPhase(msg) => f.write_str(msg),
            Self::ChunkTooLarge(n) => write!(f, "Checkpoint chunk exceeds limit ({n} bytes)."),
        }
    }
}

impl std::error::Error for CheckpointError {}

#[derive(Clone, Copy)]
struct TermSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Incremental Checkpoint v1 applier for `alacritty_terminal::Term`.
#[derive(Debug, Default)]
pub struct CheckpointApplier {
    active: bool,
    seen_inline_images: bool,
}

impl CheckpointApplier {
    pub fn is_restoring(&self) -> bool {
        self.active
    }

    pub fn seen_inline_images(&self) -> bool {
        self.seen_inline_images
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.seen_inline_images = false;
    }

    /// Apply one `Checkpoint` message to `(term, parser)`.
    /// Returns `Ok(true)` when `Checkpoint::End` completes restoration, `Ok(false)` otherwise.
    pub fn apply<E: EventListener>(
        &mut self,
        part: &Checkpoint,
        term: &mut Term<E>,
        parser: &mut Processor<impl Timeout>,
        config: Config,
        make_listener: impl FnOnce() -> E,
    ) -> Result<bool, CheckpointError> {
        match part {
            Checkpoint::Begin { version, cols, rows, .. } => {
                if self.active {
                    return Err(CheckpointError::UnexpectedPhase("Unexpected checkpoint begin."));
                }
                if *version != CHECKPOINT_VERSION {
                    return Err(CheckpointError::UnsupportedVersion(*version));
                }
                if !valid_terminal_size(*cols, *rows) {
                    return Err(CheckpointError::InvalidGeometry { cols: *cols, rows: *rows });
                }
                *term = Term::new(
                    config,
                    &TermSize { cols: usize::from(*cols), rows: usize::from(*rows) },
                    make_listener(),
                );
                *parser = Processor::new();
                self.active = true;
                self.seen_inline_images = false;
                Ok(false)
            }
            Checkpoint::Data { data, .. } => {
                if !self.active {
                    return Err(CheckpointError::UnexpectedPhase("Missing checkpoint begin."));
                }
                if data.len() > MAX_CHECKPOINT_CHUNK_BYTES {
                    return Err(CheckpointError::ChunkTooLarge(data.len()));
                }
                if data.contains(INLINE_IMAGE_TILE_PREFIX) {
                    self.seen_inline_images = true;
                }
                parser.advance(term, data.as_bytes());
                Ok(false)
            }
            Checkpoint::End { footer } => {
                if !self.active {
                    return Err(CheckpointError::UnexpectedPhase("Missing checkpoint begin."));
                }
                if footer.len() > MAX_CHECKPOINT_CHUNK_BYTES {
                    return Err(CheckpointError::ChunkTooLarge(footer.len()));
                }
                if footer.contains(INLINE_IMAGE_TILE_PREFIX) {
                    self.seen_inline_images = true;
                }
                parser.advance(term, footer.as_bytes());
                self.active = false;
                Ok(true)
            }
        }
    }
}

/// Convenience helper: restore a complete slice of `Checkpoint` parts into `(term, parser)`.
/// Returns `Ok(seen_inline_images)`.
pub fn restore_checkpoint<E: EventListener>(
    parts: &[Checkpoint],
    term: &mut Term<E>,
    parser: &mut Processor<impl Timeout>,
    config: Config,
    listener: E,
) -> Result<bool, CheckpointError> {
    let mut applier = CheckpointApplier::default();
    let mut listener = Some(listener);
    let mut finished = false;
    for part in parts {
        if finished {
            return Err(CheckpointError::UnexpectedPhase("Extra checkpoint part after end."));
        }
        finished = applier.apply(part, term, parser, config.clone(), || {
            listener.take().expect("checkpoint begin called once")
        })?;
    }
    if !finished {
        return Err(CheckpointError::UnexpectedPhase("Incomplete checkpoint."));
    }
    Ok(applier.seen_inline_images())
}

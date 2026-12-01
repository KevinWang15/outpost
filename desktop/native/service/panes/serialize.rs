//! A restored buffer as the escape sequences that redraw it: @xterm/addon-serialize's
//! string serializer (0.14), over cells decoded from a checkpoint, so a pane is
//! restored byte for byte as xterm itself would redraw it. Rows arrive in order
//! and are written as they come; only the next row is held back, for its wrap.
use std::fmt::Write;

const CM_MASK: u32 = 0x0300_0000;
const CM_P16: u32 = 0x0100_0000;
const CM_P256: u32 = 0x0200_0000;
const CM_RGB: u32 = 0x0300_0000;

/// What xterm compares to decide whether text needs a new rendition: its colors,
/// its flags, and `isUnderline()` (1 for an underline style or link, else the flag).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: u32,
    pub bg: u32,
    pub underline: u32,
}

impl Style {
    fn is_default(self) -> bool {
        self.fg == 0 && self.bg == 0
    }
    fn same_fg(self, other: Self) -> bool {
        self.fg & CM_MASK == other.fg & CM_MASK && color(self.fg) == color(other.fg)
    }
    fn same_bg(self, other: Self) -> bool {
        self.bg & CM_MASK == other.bg & CM_MASK && color(self.bg) == color(other.bg)
    }
    fn flags(self) -> [u32; 9] {
        [
            self.fg & 0x0400_0000,
            self.fg & 0x0800_0000,
            self.underline,
            self.bg & 0x4000_0000,
            self.fg & 0x2000_0000,
            self.fg & 0x4000_0000,
            self.bg & 0x0400_0000,
            self.bg & 0x0800_0000,
            self.fg & 0x8000_0000,
        ]
    }
}

fn color(value: u32) -> i64 {
    match value & CM_MASK {
        CM_P16 | CM_P256 => (value & 0xff).into(),
        CM_RGB => (value & 0x00ff_ffff).into(),
        _ => -1,
    }
}

/// The SGR parameters that change `old` into `cell` (`_diffStyle`).
fn diff(cell: Style, old: Style) -> Vec<u32> {
    let mut sgr = Vec::new();
    let (fg_changed, bg_changed) = (!cell.same_fg(old), !cell.same_bg(old));
    let (flags, old_flags) = (cell.flags(), old.flags());
    if !fg_changed && !bg_changed && flags == old_flags {
        return sgr;
    }
    if cell.is_default() {
        if !old.is_default() {
            sgr.push(0);
        }
        return sgr;
    }
    for (changed, value, base, bright, extended) in
        [(fg_changed, cell.fg, 30, 90, 38), (bg_changed, cell.bg, 40, 100, 48)]
    {
        if !changed {
            continue;
        }
        let index = value & 0xff;
        match value & CM_MASK {
            CM_RGB => sgr.extend([extended, 2, (value >> 16) & 0xff, (value >> 8) & 0xff, value & 0xff]),
            CM_P16 | CM_P256 if index >= 16 => sgr.extend([extended, 5, index]),
            CM_P16 | CM_P256 => sgr.push(if index & 8 != 0 { bright } else { base } + (index & 7)),
            _ => sgr.push(base + 9),
        }
    }
    // inverse, bold, underline, overline, blink, invisible, italic, dim, strikethrough
    const CODES: [(u32, u32); 9] =
        [(7, 27), (1, 22), (4, 24), (53, 55), (5, 25), (8, 28), (3, 23), (2, 22), (9, 29)];
    for ((on, off), (flag, old_flag)) in CODES.into_iter().zip(flags.into_iter().zip(old_flags)) {
        if flag != old_flag {
            sgr.push(if flag != 0 { on } else { off });
        }
    }
    sgr
}

/// What a cell shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Text {
    Empty,
    Char(char),
    Combined(Box<str>),
}

/// One decoded cell: how wide it is (0 behind a wide character), what it shows, and its style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub width: u8,
    pub text: Text,
    pub style: Style,
}

impl Cell {
    /// xterm's null cell, as a blank row is filled with.
    pub fn blank() -> Self {
        Self { width: 1, text: Text::Empty, style: Style::default() }
    }
    fn has_text(&self) -> bool {
        self.text != Text::Empty
    }
}

/// One buffer row, with every column.
#[derive(Debug)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
}

/// One buffer's rows as escape sequences (`StringSerializeHandler`).
pub struct Serializer {
    rows: usize,
    count: usize,
    pending: Option<Row>,
    content: String,
    /// Where each row's text ends in `content`, and where its separator ends.
    ends: Vec<(usize, usize)>,
    nulls: usize,
    cursor_style: Style,
    /// Whether a rendition was written yet; until then the cursor style's cell is the first one.
    styled: bool,
    first: Style,
    background: Style,
    last_cursor: (i64, i64),
    last_content: (i64, i64),
}

fn sequence(out: &mut String, count: impl std::fmt::Display, end: char) {
    let _ = write!(out, "\x1b[{count}{end}");
}

fn rendition(out: &mut String, sgr: &[u32]) {
    out.push_str("\x1b[");
    for (i, value) in sgr.iter().enumerate() {
        if i > 0 {
            out.push(';');
        }
        let _ = write!(out, "{value}");
    }
    out.push('m');
}

impl Serializer {
    /// For a terminal with this many rows.
    pub fn new(rows: usize) -> Self {
        Self {
            rows,
            count: 0,
            pending: None,
            content: String::new(),
            ends: Vec::new(),
            nulls: 0,
            cursor_style: Style::default(),
            styled: false,
            first: Style::default(),
            background: Style::default(),
            last_cursor: (0, 0),
            last_content: (0, 0),
        }
    }

    /// The buffer's next row.
    pub fn push(&mut self, row: Row) {
        if let Some(previous) = self.pending.take() {
            self.row(&previous, Some(&row));
        }
        self.pending = Some(row);
    }

    /// Whether no row has arrived.
    pub fn is_empty(&self) -> bool {
        self.pending.is_none() && self.count == 0
    }

    fn row(&mut self, line: &Row, next: Option<&Row>) {
        let row = self.count as i64;
        if row == 0 {
            self.first = line.cells[0].style;
        }
        for (col, cell) in line.cells.iter().enumerate() {
            self.cell(cell, row, col as i64);
        }
        self.row_end(line, next, row);
        self.count += 1;
    }

    fn cell(&mut self, cell: &Cell, row: i64, col: i64) {
        if cell.width == 0 {
            return;
        }
        let empty = !cell.has_text();
        let sgr = diff(cell.style, self.cursor_style);
        let changed = if empty { !self.cursor_style.same_bg(cell.style) } else { !sgr.is_empty() };
        if changed {
            if self.nulls > 0 {
                if !self.cursor_style.same_bg(self.background) {
                    sequence(&mut self.content, self.nulls, 'X');
                }
                sequence(&mut self.content, self.nulls, 'C');
                self.nulls = 0;
            }
            self.last_cursor = (row, col);
            self.last_content = (row, col);
            rendition(&mut self.content, &sgr);
            self.cursor_style = cell.style;
            self.styled = true;
        }
        match &cell.text {
            Text::Empty => self.nulls += usize::from(cell.width),
            text => {
                if self.nulls > 0 {
                    if !self.cursor_style.same_bg(self.background) {
                        sequence(&mut self.content, self.nulls, 'X');
                    }
                    sequence(&mut self.content, self.nulls, 'C');
                    self.nulls = 0;
                }
                match text {
                    Text::Char(c) => self.content.push(*c),
                    Text::Combined(s) => self.content.push_str(s),
                    Text::Empty => {}
                }
                let end = (row, col + i64::from(cell.width));
                self.last_cursor = end;
                self.last_content = end;
            }
        }
    }

    fn row_end(&mut self, line: &Row, next: Option<&Row>, row: i64) {
        if self.nulls > 0 && !self.cursor_style.same_bg(self.background) {
            sequence(&mut self.content, self.nulls, 'X');
        }
        let text_end = self.content.len();
        if let Some(next) = next {
            // Past the first screenful, erased cells take the background of the cell
            // the current rendition came from.
            if row >= self.rows as i64 {
                self.background = if self.styled { self.cursor_style } else { self.first };
            }
            if !next.wrapped {
                self.content.push_str("\r\n");
                self.last_cursor = (row + 1, 0);
            } else {
                let cols = line.cells.len();
                let (last, second, first) = (&line.cells[cols - 1], &line.cells[cols - 2], &next.cells[0]);
                let double = first.width > 1;
                let room = if first.has_text() && double { self.nulls <= 1 } else { self.nulls == 0 };
                let natural = room
                    && (((last.has_text() || last.width == 0) && last.style.same_bg(first.style))
                        || (double
                            && (second.has_text() || second.width == 0)
                            && last.style.same_bg(first.style)
                            && second.style.same_bg(first.style)));
                if !natural {
                    // Print past the end to force the wrap, then erase what forced it.
                    self.content.push_str(&"-".repeat(self.nulls + 1));
                    self.content.push_str("\x1b[1D\x1b[1X");
                    if self.nulls > 0 {
                        let filled = cols as i64 - self.nulls as i64;
                        self.content.push_str("\x1b[A");
                        sequence(&mut self.content, filled, 'C');
                        sequence(&mut self.content, self.nulls, 'X');
                        sequence(&mut self.content, filled, 'D');
                        self.content.push_str("\x1b[B");
                    }
                    self.last_content = (row + 1, 0);
                    self.last_cursor = (row + 1, 0);
                }
            }
        }
        self.ends.push((text_end, self.content.len()));
        self.nulls = 0;
    }

    /// The whole buffer, then the moves that put the cursor at `cursor` (row from the
    /// buffer's top, column) and the rendition that leaves `attributes` current.
    /// None for a buffer without rows, which xterm cannot serialize.
    pub fn finish(mut self, cursor: (i64, i64), attributes: Style) -> Option<String> {
        if let Some(last) = self.pending.take() {
            self.row(&last, None);
        }
        let mut rows = self.ends.len();
        if rows == 0 {
            return None;
        }
        // Without history, nothing follows the last row with content.
        if self.count <= self.rows {
            rows = (self.last_content.0 + 1) as usize;
            self.last_cursor = self.last_content;
        }
        let end = self.ends[rows - 1].0;
        let mut content = self.content;
        content.truncate(end);
        if cursor != self.last_cursor {
            let (down, right) = (cursor.0 - self.last_cursor.0, cursor.1 - self.last_cursor.1);
            if down != 0 {
                sequence(&mut content, down.abs(), if down > 0 { 'B' } else { 'A' });
            }
            if right != 0 {
                sequence(&mut content, right.abs(), if right > 0 { 'C' } else { 'D' });
            }
        }
        let sgr = diff(attributes, self.cursor_style);
        if !sgr.is_empty() {
            rendition(&mut content, &sgr);
        }
        Some(content)
    }
}

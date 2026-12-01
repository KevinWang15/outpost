//! A machine's terminal checkpoint (shared/terminalState.ts): the cells of both
//! buffers in xterm 6.0's packed layout, their links, and the terminal's state,
//! checked as `CheckpointReader` checks them, and the controls that restore its
//! cursor, margins, tab stops and modes.
use super::{
    protocol::{integer, terminal_size},
    serialize::{Cell, Row, Serializer, Style, Text},
};
use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use serde::{Deserialize, Deserializer, de::Error};
use serde_json::{Map, Value};
use std::{collections::HashMap, fmt::Write};

const IS_COMBINED: u32 = 0x0020_0000;
const CODEPOINT: u32 = 0x001f_ffff;
const HAS_EXTENDED: u32 = 0x1000_0000;
const UNDERLINE: u32 = 0x1000_0000;
const UNDERLINE_STYLE: u32 = 0x1c00_0000;
/// Base64 as `atob` reads it: padding optional.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// An xterm attribute word: JavaScript keeps them as 32-bit integers of either sign.
#[derive(Clone, Copy, Debug)]
pub struct Bits(pub u32);

impl<'de> Deserialize<'de> for Bits {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = i64::deserialize(d)?;
        if !(-0x8000_0000..=0xffff_ffff).contains(&value) {
            return Err(D::Error::custom("not a 32-bit attribute"));
        }
        Ok(Self(value as u32))
    }
}

/// Colors, flags and extended attributes (underline style, link) of the cursor.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Attributes {
    pub fg: Bits,
    pub bg: Bits,
    pub ext: Bits,
    pub url: Bits,
}

/// xterm's `isUnderline()`: 1 for an underline style or a link, else the underline flag.
fn underline(fg: u32, bg: u32, extended: Option<(u32, u32)>) -> u32 {
    let style = |(ext, url): (u32, u32)| if url != 0 { 5 } else { (ext & UNDERLINE_STYLE) >> 26 };
    if bg & HAS_EXTENDED != 0 && extended.is_some_and(|e| style(e) != 0) { 1 } else { fg & UNDERLINE }
}

impl Attributes {
    pub fn style(&self) -> Style {
        let (fg, bg) = (self.fg.0, self.bg.0);
        Style { fg, bg, underline: underline(fg, bg, Some((self.ext.0, self.url.0))) }
    }
}

/// One buffer's cursor, margins, tab stops and saved cursor.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BufferState {
    pub x: i64,
    pub y: i64,
    pub ybase: i64,
    pub scroll_top: i64,
    pub scroll_bottom: i64,
    pub tabs: Map<String, Value>,
    pub saved_x: i64,
    pub saved_y: i64,
    pub saved_attributes: Attributes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Buffer {
    Normal,
    Alt,
}

/// The terminal's state when the checkpoint was taken (`CheckpointState`), as much
/// of it as a restore uses.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub active: Buffer,
    pub normal: BufferState,
    pub alt: BufferState,
    pub modes: Map<String, Value>,
    pub dec: Map<String, Value>,
    pub cursor_hidden: bool,
    pub mouse_protocol: String,
    pub mouse_encoding: String,
    pub attributes: Attributes,
    pub colors: Map<String, Value>,
}

impl State {
    pub fn buffer(&self, buffer: Buffer) -> &BufferState {
        match buffer {
            Buffer::Normal => &self.normal,
            Buffer::Alt => &self.alt,
        }
    }
}

/// Whether a value counts as true in JavaScript.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// The keys of an object that are column or color indexes, in ascending order, as
/// JavaScript lists them.
fn indexes(object: &Map<String, Value>) -> Vec<(u32, &Value)> {
    let mut keys: Vec<_> = object
        .iter()
        .filter_map(|(key, value)| {
            key.parse::<u32>().ok().filter(|n| n.to_string() == *key).map(|n| (n, value))
        })
        .collect();
    keys.sort_by_key(|(n, _)| *n);
    keys
}

/// A cell line as the checkpoint sends it (`CellLine`).
#[derive(Deserialize)]
struct LineData {
    cells: String,
    repeat: Value,
    #[serde(default)]
    wrapped: bool,
    #[serde(default)]
    combined: HashMap<String, String>,
    extended: Vec<(Value, Bits, Bits)>,
}

/// Whether text may go into a restored terminal: no control characters, so cells
/// can never carry escape sequences.
fn printable(c: char) -> bool {
    !c.is_control()
}

/// A checkpoint line as a row, and the links its cells carry (column, link ID).
fn decode_line(value: &Value, cols: usize) -> Result<(Row, Vec<(usize, u32)>), &'static str> {
    const INVALID: &str = "Invalid checkpoint cells";
    let line: LineData = serde_json::from_value(value.clone()).map_err(|_| INVALID)?;
    let bytes = BASE64.decode(&line.cells).map_err(|_| INVALID)?;
    let columns = bytes.len() / 12;
    if bytes.len() % 12 != 0
        || columns < 1
        || columns > cols
        || integer(&line.repeat) != Some((cols - columns) as i64)
    {
        return Err(INVALID);
    }
    let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().expect("four bytes"));
    let mut extended = HashMap::new();
    let mut links = Vec::new();
    for (column, ext, url) in &line.extended {
        let column = integer(column)
            .filter(|c| (0..cols as i64).contains(c))
            .ok_or("Invalid cell attribute")? as usize;
        extended.insert(column, (ext.0, url.0));
        links.push((column, url.0));
    }
    let mut cells = Vec::with_capacity(cols);
    for col in 0..cols {
        let source = col.min(columns - 1) * 3;
        let (content, fg, bg) = (word(source), word(source + 1), word(source + 2));
        let width = content >> 22;
        if width > 2 {
            return Err(INVALID);
        }
        let text = if content & IS_COMBINED != 0 {
            let text =
                line.combined.get(&col.to_string()).filter(|t| !t.is_empty() && t.chars().all(printable));
            Text::Combined(text.ok_or(INVALID)?.as_str().into())
        } else {
            match content & CODEPOINT {
                0 => Text::Empty,
                code => Text::Char(char::from_u32(code).filter(|c| printable(*c)).ok_or(INVALID)?),
            }
        };
        let ext = extended.get(&col).copied();
        if bg & HAS_EXTENDED != 0 && ext.is_none() {
            return Err(INVALID);
        }
        cells.push(Cell {
            width: width as u8,
            text,
            style: Style { fg, bg, underline: underline(fg, bg, ext) },
        });
    }
    Ok((Row { cells, wrapped: line.wrapped }, links))
}

/// A checkpoint being received: its header, the rows so far and the links they carry.
pub struct Checkpoint {
    pub cols: usize,
    pub rows: usize,
    pub state: State,
    pub serializers: [Option<Serializer>; 2],
    lines: [usize; 2],
    /// Linked cells per buffer: line in the checkpoint, column, link ID.
    pub links: [Vec<(i64, usize, u32)>; 2],
    pub uris: HashMap<u64, String>,
}

impl Checkpoint {
    /// From its `begin` part, for a pane that keeps `history` lines.
    pub fn begin(part: &Map<String, Value>, history: u64) -> Result<Self, &'static str> {
        const UNSUPPORTED: &str = "Unsupported terminal checkpoint";
        let field = |name: &str| part.get(name).unwrap_or(&Value::Null);
        let (cols, rows) = terminal_size(field("cols"), field("rows")).ok_or(UNSUPPORTED)?;
        let state: State = serde_json::from_value(field("state").clone()).map_err(|_| UNSUPPORTED)?;
        if integer(field("version")) != Some(3)
            || !(0..=history as i64).contains(&state.normal.ybase)
            || state.alt.ybase != 0
        {
            return Err(UNSUPPORTED);
        }
        let rows = usize::from(rows);
        // Only the active buffer is shown, and the normal one is always written.
        let alt = (state.active == Buffer::Alt).then(|| Serializer::new(rows));
        Ok(Self {
            cols: cols.into(),
            rows,
            state,
            serializers: [Some(Serializer::new(rows)), alt],
            lines: [0, 0],
            links: [Vec::new(), Vec::new()],
            uris: HashMap::new(),
        })
    }

    /// A `links` part: up to eight link IDs and their URIs.
    pub fn links(&mut self, part: &Map<String, Value>) -> Result<(), &'static str> {
        const INVALID: &str = "Invalid checkpoint link";
        let links = part
            .get("links")
            .and_then(Value::as_array)
            .filter(|l| l.len() <= 8)
            .ok_or("Invalid checkpoint links")?;
        for link in links {
            let id = link
                .get(0)
                .and_then(integer)
                .filter(|id| {
                    *id > 0 && *id <= 9_007_199_254_740_991 && !self.uris.contains_key(&(*id as u64))
                })
                .ok_or(INVALID)?;
            let uri = link.get(1).and_then(|data| data.get("uri")).and_then(Value::as_str).ok_or(INVALID)?;
            self.uris.insert(id as u64, uri.to_owned());
        }
        Ok(())
    }

    /// A `lines` part: up to eight rows of one buffer, in order.
    pub fn lines(&mut self, part: &Map<String, Value>) -> Result<(), &'static str> {
        let buffer = match part.get("buffer").and_then(Value::as_str) {
            Some("normal") => Buffer::Normal,
            Some("alt") => Buffer::Alt,
            _ => return Err("Invalid checkpoint lines"),
        };
        let lines = part
            .get("lines")
            .and_then(Value::as_array)
            .filter(|l| l.len() <= 8)
            .ok_or("Invalid checkpoint lines")?;
        let index = buffer as usize;
        let limit = self.rows + if buffer == Buffer::Normal { self.state.normal.ybase as usize } else { 0 };
        let first = self.lines[index];
        if part.get("first").and_then(integer) != Some(first as i64) || first + lines.len() > limit {
            return Err("Invalid checkpoint length");
        }
        for (offset, line) in lines.iter().enumerate() {
            let (row, links) = decode_line(line, self.cols)?;
            let at = (first + offset) as i64;
            self.links[index]
                .extend(links.into_iter().filter(|(_, id)| *id != 0).map(|(col, id)| (at, col, id)));
            if let Some(serializer) = &mut self.serializers[index] {
                serializer.push(row);
            }
        }
        self.lines[index] += lines.len();
        Ok(())
    }
}

/// The SGR that sets exactly these attributes.
fn rendition(attributes: &Attributes) -> String {
    let (fg, bg) = (attributes.fg.0, attributes.bg.0);
    let mut sgr = vec![0];
    for (value, mask, code) in [
        (fg, 0x0800_0000, 1),
        (bg, 0x0800_0000, 2),
        (bg, 0x0400_0000, 3),
        (fg, 0x1000_0000, 4),
        (fg, 0x2000_0000, 5),
        (fg, 0x0400_0000, 7),
        (fg, 0x4000_0000, 8),
        (fg, 0x8000_0000, 9),
    ] {
        if value & mask != 0 {
            sgr.push(code);
        }
    }
    for (value, code) in [(fg, 38), (bg, 48)] {
        match (value >> 24) & 3 {
            3 => sgr.extend([code, 2, (value >> 16) & 255, (value >> 8) & 255, value & 255]),
            0 => {}
            _ => sgr.extend([code, 5, value & 255]),
        }
    }
    let sgr: Vec<String> = sgr.iter().map(u32::to_string).collect();
    format!("\x1b[{}m", sgr.join(";"))
}

/// Tab stops, margins, the saved cursor and the cursor of one buffer (`bufferControls`).
/// Only numbers and fixed sequences, never anything the session wrote.
pub fn buffer_controls(state: &State, buffer: &BufferState, cols: usize, rows: usize) -> String {
    let coord = |value: i64, limit: usize| value.clamp(0, limit as i64 - 1) + 1;
    let cursor = |x: i64, y: i64| format!("\x1b[{};{}H", coord(y, rows), coord(x, cols));
    let mut controls = String::from("\x1b[?6l\x1b[3g");
    for (column, value) in indexes(&buffer.tabs) {
        if truthy(Some(value)) && (column as usize) < cols {
            controls += &cursor(column.into(), 0);
            controls += "\x1bH";
        }
    }
    let _ =
        write!(controls, "\x1b[{};{}r", coord(buffer.scroll_top, rows), coord(buffer.scroll_bottom, rows));
    controls += &cursor(buffer.saved_x, buffer.saved_y - buffer.ybase);
    controls += &rendition(&buffer.saved_attributes);
    controls += "\x1b7";
    controls += &cursor(buffer.x, buffer.y);
    controls += &rendition(&state.attributes);
    controls
}

/// Cursor visibility, mouse encoding and the colors the session set (`terminalControls`).
pub fn terminal_controls(state: &State) -> String {
    let mut controls = String::from(if state.cursor_hidden { "\x1b[?25l" } else { "\x1b[?25h" });
    if state.mouse_encoding == "SGR" {
        controls += "\x1b[?1006h";
    }
    for (index, color) in indexes(&state.colors) {
        let Some(color) = color.as_array().filter(|c| c.len() == 3) else { continue };
        let channels: Vec<i64> = color.iter().filter_map(integer).filter(|n| (0..=255).contains(n)).collect();
        if index > 258 || channels.len() != 3 {
            continue;
        }
        let code = if index < 256 { format!("4;{index}") } else { (index - 256 + 10).to_string() };
        let _ = write!(
            controls,
            "\x1b]{code};rgb:{:02x}/{:02x}/{:02x}\x1b\\",
            channels[0], channels[1], channels[2]
        );
    }
    controls
}

/// The modes xterm's serializer writes after the buffers (`_serializeModes`).
pub fn modes(state: &State) -> String {
    let dec = |name: &str| truthy(state.dec.get(name));
    let mut modes = String::new();
    for (on, sequence) in [
        (dec("applicationCursorKeys"), "\x1b[?1h"),
        (dec("applicationKeypad"), "\x1b[?66h"),
        (dec("bracketedPasteMode"), "\x1b[?2004h"),
        (truthy(state.modes.get("insertMode")), "\x1b[4h"),
        (dec("origin"), "\x1b[?6h"),
        (dec("reverseWraparound"), "\x1b[?45h"),
        (dec("sendFocus"), "\x1b[?1004h"),
        (state.dec.get("wraparound") == Some(&Value::Bool(false)), "\x1b[?7l"),
    ] {
        if on {
            modes += sequence;
        }
    }
    modes += match state.mouse_protocol.as_str() {
        "X10" => "\x1b[?9h",
        "VT200" => "\x1b[?1000h",
        "DRAG" => "\x1b[?1002h",
        "ANY" => "\x1b[?1003h",
        _ => "",
    };
    modes
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::json;

    fn cells(words: &[u32]) -> String {
        STANDARD.encode(words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>())
    }

    #[test]
    fn lines_are_decoded_and_checked() {
        let a = 'a' as u32 | 1 << 22;
        let line = json!({"cells": cells(&[a, 0x0100_0001, 0, 0, 0, 0]), "repeat": 2, "wrapped": true,
            "combined": {}, "extended": []});
        let (row, links) = decode_line(&line, 4).unwrap();
        assert_eq!(row.cells.len(), 4);
        assert_eq!(row.cells[0].text, Text::Char('a'));
        assert_eq!(row.cells[0].style.fg, 0x0100_0001);
        assert_eq!(row.cells[3].text, Text::Empty, "the last cell repeats");
        assert!(row.wrapped && links.is_empty());
        let escape =
            json!({"cells": cells(&[0x1b | 1 << 22, 0, 0]), "repeat": 3, "combined": {}, "extended": []});
        assert_eq!(
            decode_line(&escape, 4).unwrap_err(),
            "Invalid checkpoint cells",
            "cells never carry controls"
        );
        let short = json!({"cells": cells(&[a, 0, 0]), "repeat": 1, "combined": {}, "extended": []});
        assert_eq!(decode_line(&short, 4).unwrap_err(), "Invalid checkpoint cells");
        let combined = json!({"cells": cells(&[IS_COMBINED | 1 << 22, 0, 0, 1 << 22, 0, 0]), "repeat": 2,
            "combined": {"0": "e\u{301}"}, "extended": []});
        assert_eq!(decode_line(&combined, 4).unwrap().0.cells[0].text, Text::Combined("e\u{301}".into()));
        let linked = json!({"cells": cells(&[a, 0, HAS_EXTENDED]), "repeat": 3, "combined": {},
            "extended": [[0, 0, 7], [1, 0, 7], [2, 0, 7], [3, 0, 7]]});
        let (row, links) = decode_line(&linked, 4).unwrap();
        assert_eq!(row.cells[0].style.underline, 1, "xterm underlines linked cells");
        assert_eq!(links, [(0, 7), (1, 7), (2, 7), (3, 7)]);
        let outside =
            json!({"cells": cells(&[a, 0, 0]), "repeat": 3, "combined": {}, "extended": [[4, 0, 1]]});
        assert_eq!(decode_line(&outside, 4).unwrap_err(), "Invalid cell attribute");
    }

    #[test]
    fn controls_are_numbers_and_fixed_sequences() {
        let attributes = json!({"fg": 0x0b00_0102u32, "bg": -0x8000_0000i64, "ext": 0, "url": 0});
        let buffer = json!({"x": 3, "y": 1, "ybase": 2, "scrollTop": 0, "scrollBottom": 9, "tabs": {"8": true, "08": true, "500": true, "16": false},
            "savedX": 99, "savedY": 3, "savedAttributes": {"fg": 0, "bg": 0, "ext": 0, "url": 0}});
        let state: State =
            serde_json::from_value(json!({"active": "normal", "normal": buffer, "alt": buffer,
            "modes": {"insertMode": true}, "dec": {"origin": true, "wraparound": false}, "cursorHidden": true,
            "mouseProtocol": "DRAG", "mouseEncoding": "SGR", "attributes": attributes,
            "colors": {"1": [255, 0, 0], "257": [1, 2, 3], "300": [0, 0, 0], "2": [256, 0, 0]}}))
            .unwrap();
        assert_eq!(rendition(&state.attributes), "\x1b[0;1;38;2;0;1;2m");
        assert_eq!(
            buffer_controls(&state, &state.normal, 20, 10),
            "\x1b[?6l\x1b[3g\x1b[1;9H\x1bH\x1b[1;10r\x1b[2;20H\x1b[0m\x1b7\x1b[2;4H\x1b[0;1;38;2;0;1;2m"
        );
        assert_eq!(
            terminal_controls(&state),
            "\x1b[?25l\x1b[?1006h\x1b]4;1;rgb:ff/00/00\x1b\\\x1b]11;rgb:01/02/03\x1b\\"
        );
        assert_eq!(modes(&state), "\x1b[4h\x1b[?6h\x1b[?7l\x1b[?1002h");
    }
}

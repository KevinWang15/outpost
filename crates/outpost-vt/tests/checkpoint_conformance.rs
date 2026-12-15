//! Conformance suite for Checkpoint v1 capture & restore across all 15 golden restore
//! fixtures plus extended VT state (undercurl/underline-color, title stack, DECSCUSR,
//! inline images, multi-chunk scrollback, sanitization, and scrollback trimming).

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Cursor, Dimensions};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle, Processor, Rgb};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use outpost_protocol::osc::{placement_sequence, InlineImageCrop, InlineImagePlacement};
use outpost_protocol::terminal::{Checkpoint, Scrollback, MAX_CHECKPOINT_CHUNK_BYTES};
use outpost_vt::{
    capture_checkpoint, restore_checkpoint, scrollback_to_lines, HeadlessTerm, DEFAULT_HISTORY,
};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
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

struct Screen {
    term: Term<VoidListener>,
    parser: Processor,
}

impl Screen {
    fn from_fixture_events(events: &[Value]) -> Self {
        let mut screen = Self {
            term: Term::new(
                Config { scrolling_history: DEFAULT_HISTORY, ..Default::default() },
                &Size { cols: 2, rows: 2 },
                VoidListener,
            ),
            parser: Processor::new(),
        };
        for event in events {
            match event["event"].as_str().unwrap_or_default() {
                "reset" => {
                    let cols = event["cols"].as_u64().unwrap() as usize;
                    let rows = event["rows"].as_u64().unwrap() as usize;
                    screen.term = Term::new(
                        Config { scrolling_history: DEFAULT_HISTORY, ..Default::default() },
                        &Size { cols, rows },
                        VoidListener,
                    );
                    screen.parser = Processor::new();
                }
                "output" => {
                    let bytes = STANDARD.decode(event["data"].as_str().unwrap()).unwrap();
                    screen.parser.advance(&mut screen.term, &bytes);
                }
                "links" => {
                    for cell in event["cells"].as_array().unwrap() {
                        let line = cell[0].as_i64().unwrap();
                        let col = cell[1].as_u64().unwrap() as usize;
                        let id = cell[2].as_str();
                        let uri = cell[3].as_str().unwrap();
                        let link = Hyperlink::new(id, uri.into());
                        if line >= -(screen.term.history_size() as i64)
                            && line < screen.term.screen_lines() as i64
                            && col < screen.term.columns()
                        {
                            screen.term.grid_mut()[Line(line as i32)][Column(col)]
                                .set_hyperlink(Some(link));
                        }
                    }
                }
                "cursor" => {
                    let x = event["x"].as_u64().unwrap_or(0);
                    let y = event["y"].as_u64().unwrap_or(0);
                    let cols = screen.term.columns() as u64;
                    let rows = screen.term.screen_lines() as u64;
                    let cursor = &mut screen.term.grid_mut().cursor;
                    cursor.point =
                        Point::new(Line(y.min(rows - 1) as i32), Column(x.min(cols - 1) as usize));
                    cursor.input_needs_wrap = x >= cols;
                }
                "barrier" => {}
                other => panic!("unexpected fixture event {other}"),
            }
        }
        screen
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    fn snapshot(&self) -> Snapshot {
        let grid = self.term.grid();
        let history = self.term.history_size() as i32;
        let lines = (-history..self.term.screen_lines() as i32)
            .map(|line| {
                (0..self.term.columns())
                    .map(|col| normalize_cell(&grid[Line(line)][Column(col)]))
                    .collect()
            })
            .collect();
        Snapshot {
            mode: *self.term.mode(),
            lines,
            cursor: normalize_cursor(&grid.cursor),
            saved: normalize_cursor(&grid.saved_cursor),
            colors: (0..269).map(|i| self.term.colors()[i]).collect(),
            scroll_region: (self.term.scroll_region().start.0, self.term.scroll_region().end.0),
            tab_stops: self.term.tab_stops(),
            title: self.term.title().map(str::to_owned),
            title_stack: self.term.title_stack().to_vec(),
            cursor_style: self.term.explicit_cursor_style(),
        }
    }
}

/// Normalize cell for semantic comparison: compare hyperlink URI (allowing auto-generated
/// `_alacritty` IDs to differ only if absent) and treat `\t` as visually equivalent to `' '`.
fn normalize_cell(cell: &Cell) -> Cell {
    let mut c = cell.clone();
    if c.c == '\t' {
        c.c = ' ';
    }
    if let Some(link) = c.hyperlink() {
        let norm_id: Option<&str> = if link.id().ends_with("_alacritty") {
            Some("_auto")
        } else {
            Some(link.id())
        };
        c.set_hyperlink(Some(Hyperlink::new(norm_id, link.uri().to_owned())));
    }
    c
}

fn normalize_cursor(cursor: &Cursor<Cell>) -> Cursor<Cell> {
    let mut c = cursor.clone();
    c.template = normalize_cell(&c.template);
    c
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    mode: TermMode,
    lines: Vec<Vec<Cell>>,
    cursor: Cursor<Cell>,
    saved: Cursor<Cell>,
    colors: Vec<Option<Rgb>>,
    scroll_region: (i32, i32),
    tab_stops: Vec<usize>,
    title: Option<String>,
    title_stack: Vec<Option<String>>,
    cursor_style: Option<CursorStyle>,
}

/// Behavioral probe exercising saved cursor, charset, rendition, tab stops, and scroll margins.
fn probe(cols: usize, rows: usize) -> Vec<u8> {
    let mut probe = String::from("\x1b8saved\x1b[?6l\x1b[0m\x1b[1;1H");
    probe += &"\t|".repeat(cols);
    probe += "\x1b[1;1H";
    probe += &"\n".repeat(rows * 2);
    probe += "end\x1b[2;1H\x1bMup";
    probe.into_bytes()
}

fn assert_terms_match(label: &str, original: &mut Screen, restored: &mut Screen) {
    assert_eq!(original.snapshot(), restored.snapshot(), "{label}: screens differ after restore");
    let (cols, rows) = (original.term.columns(), original.term.screen_lines());
    let p = probe(cols, rows);
    original.feed(&p);
    restored.feed(&p);
    assert_eq!(
        original.snapshot(),
        restored.snapshot(),
        "{label}: terminals behave differently after probe"
    );
}

#[test]
fn all_15_golden_restore_fixtures_round_trip_through_checkpoint_v1() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/restore");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("restore fixtures directory")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 15, "expected all 15 golden restore fixtures");

    let mut dumped = Vec::new();
    for path in paths {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let fixture: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let events = fixture["events"].as_array().unwrap();
        let scrollback: Option<Scrollback> =
            serde_json::from_value(fixture["scrollback"].clone()).unwrap();
        let max_history = scrollback_to_lines(scrollback);

        let mut original = Screen::from_fixture_events(events);
        let parts = capture_checkpoint(&original.term, max_history);

        if std::env::var_os("OUTPOST_DUMP_V1_FIXTURES").is_some() {
            let grid = original.term.grid();
            let cols = original.term.columns();
            let rows = original.term.screen_lines();
            let hist = grid.history_size().min(max_history) as i32;
            let mut lines_json = Vec::new();
            let mut link_uris = std::collections::BTreeSet::new();
            for line_idx in -hist..rows as i32 {
                let row = &grid[Line(line_idx)];
                let mut text = String::new();
                for col in 0..cols {
                    let cell = &row[Column(col)];
                    if let Some(link) = cell.hyperlink() {
                        link_uris.insert(link.uri().to_owned());
                    }
                    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                        continue;
                    }
                    text.push(if cell.c.is_control() { ' ' } else { cell.c });
                    if let Some(zw) = cell.zerowidth() {
                        for &c in zw {
                            text.push(c);
                        }
                    }
                }
                let trimmed = text.trim_end_matches(' ').to_owned();
                let wrapped = line_idx > -hist
                    && grid[Line(line_idx - 1)][Column(cols - 1)].flags.contains(Flags::WRAPLINE);
                lines_json.push(serde_json::json!({ "text": trimmed, "wrapped": wrapped }));
            }
            dumped.push(serde_json::json!({
                "name": name,
                "cols": cols,
                "rows": rows,
                "altScreen": original.term.mode().contains(TermMode::ALT_SCREEN),
                "historySize": hist,
                "cursorX": grid.cursor.point.column.0,
                "cursorY": grid.cursor.point.line.0,
                "pendingWrap": grid.cursor.input_needs_wrap,
                "lines": lines_json,
                "linkUris": link_uris.into_iter().collect::<Vec<_>>(),
                "originMode": original.term.mode().contains(TermMode::ORIGIN),
                "bracketedPaste": original.term.mode().contains(TermMode::BRACKETED_PASTE),
                "mouseMode": "",
                "parts": parts,
            }));
        }

        // Verify JSON wire round-trip and chunk bounds.
        for part in &parts {
            let encoded = serde_json::to_string(part).unwrap();
            let decoded: Checkpoint = serde_json::from_str(&encoded).unwrap();
            assert_eq!(&decoded, part, "{name}: JSON round-trip mismatch");
            match part {
                Checkpoint::Data { data, .. } => {
                    assert!(
                        data.len() <= MAX_CHECKPOINT_CHUNK_BYTES,
                        "{name}: data chunk {} > limit",
                        data.len()
                    );
                }
                Checkpoint::End { footer } => {
                    assert!(
                        footer.len() <= MAX_CHECKPOINT_CHUNK_BYTES,
                        "{name}: footer {} > limit",
                        footer.len()
                    );
                }
                Checkpoint::Begin { version, .. } => assert_eq!(*version, 1),
            }
        }

        let mut restored = Screen {
            term: Term::new(Config::default(), &Size { cols: 2, rows: 2 }, VoidListener),
            parser: Processor::new(),
        };
        let seen_images = restore_checkpoint(
            &parts,
            &mut restored.term,
            &mut restored.parser,
            Config { scrolling_history: DEFAULT_HISTORY, ..Default::default() },
            VoidListener,
        )
        .unwrap_or_else(|e| panic!("{name}: restore failed: {e}"));

        if name == "image" {
            assert!(seen_images, "image fixture must report seen_inline_images");
        }

        let alt = original.term.mode().contains(TermMode::ALT_SCREEN);
        assert_terms_match(&name, &mut original, &mut restored);
        if alt {
            original.term.swap_alt();
            restored.term.swap_alt();
            assert_terms_match(&format!("{name} (normal buffer)"), &mut original, &mut restored);
        }
    }
    if let Some(dump_path) = std::env::var_os("OUTPOST_DUMP_V1_FIXTURES") {
        std::fs::write(dump_path, serde_json::to_string(&dumped).unwrap()).unwrap();
    }
}

#[test]
fn extended_attributes_title_stack_cursor_style_and_inline_images_round_trip() {
    let mut ht = HeadlessTerm::new(40, 10, None);
    let img_id = "0123456789abcdef0123456789abcdef";
    let crop_id = "fedcba9876543210fedcba9876543210";
    let seq = format!(
        concat!(
            "\x1b]2;Outer Title\x07\x1b[22;2t\x1b]2;Inner Title\x07",
            "\x1b[4:3;58:2::255:128:64;1;3mcurly\x1b[0m ",
            "\x1b[4:2;58:5:196mdouble\x1b[0m ",
            "\x1b[4:4mdotted\x1b[4:5mdashed\x1b[0m\r\n",
            "{}",
            "\r\n{}",
            "\r\n\x1b[6 q\x1b[?2004h\x1b[?1004h"
        ),
        placement_sequence(&InlineImagePlacement {
            id: img_id.into(),
            cols: 8,
            rows: 3,
            fixed: false,
            crop: None,
        }),
        placement_sequence(&InlineImagePlacement {
            id: crop_id.into(),
            cols: 6,
            rows: 2,
            fixed: true,
            crop: Some(InlineImageCrop { y: 36, h: 72 }),
        })
    );
    ht.feed_raw(seq.as_bytes());
    assert!(ht.referenced_inline_image_ids().contains(img_id));

    let parts = ht.capture_checkpoint(None);
    let mut restored_term =
        Term::new(Config::default(), &Size { cols: 2, rows: 2 }, VoidListener);
    let mut parser: Processor = Processor::new();
    let seen = restore_checkpoint(
        &parts,
        &mut restored_term,
        &mut parser,
        Config { scrolling_history: DEFAULT_HISTORY, ..Default::default() },
        VoidListener,
    )
    .unwrap();
    assert!(seen);

    assert_eq!(restored_term.title(), Some("Inner Title"));
    assert_eq!(restored_term.title_stack(), &[Some("Outer Title".to_string())]);
    assert_eq!(
        restored_term.explicit_cursor_style(),
        Some(CursorStyle { shape: CursorShape::Beam, blinking: false })
    );
    assert!(restored_term.mode().contains(TermMode::BRACKETED_PASTE | TermMode::FOCUS_IN_OUT));
    assert!(restored_term.grid()[Line(0)][Column(0)].flags.contains(Flags::UNDERCURL));
    assert_eq!(
        restored_term.grid()[Line(0)][Column(0)].underline_color(),
        Some(alacritty_terminal::vte::ansi::Color::Spec(Rgb { r: 255, g: 128, b: 64 }))
    );
    let restored_refs = outpost_vt::inline_image::referenced_image_ids(&restored_term);
    assert!(restored_refs.contains(img_id));
    assert!(restored_refs.contains(crop_id));
    let cropped_run = outpost_vt::inline_image::visible_image_runs(&restored_term)
        .into_iter()
        .find(|run| run.tile.id == crop_id)
        .expect("cropped fixed Kitty placement should survive checkpoint restore");
    assert_eq!(cropped_run.tile.crop, Some(InlineImageCrop { y: 36, h: 72 }));

    // Popping title stack restores "Outer Title".
    parser.advance(&mut restored_term, b"\x1b[23;2t");
    assert_eq!(restored_term.title(), Some("Outer Title"));
}

#[test]
fn large_scrollback_chunks_cleanly_and_respects_max_scrollback() {
    let mut ht = HeadlessTerm::new(80, 24, None);
    for i in 0..1500 {
        let line = format!(
            "\x1b[38;2;{};{};{}mRow {i:04}: The quick brown fox jumps over the lazy dog 1234567890\x1b[0m\r\n",
            (i * 3) % 256,
            (i * 7) % 256,
            (i * 11) % 256
        );
        ht.feed_raw(line.as_bytes());
    }

    // Full capture spans multiple <= 64 KiB Data chunks.
    let full = ht.capture_checkpoint(None);
    let data_chunks: Vec<_> = full
        .iter()
        .filter_map(|p| match p {
            Checkpoint::Data { data, .. } => Some(data.len()),
            _ => None,
        })
        .collect();
    assert!(data_chunks.len() >= 3, "expected multi-chunk capture, got {data_chunks:?}");
    assert!(data_chunks.iter().all(|&n| n <= MAX_CHECKPOINT_CHUNK_BYTES));

    let mut restored_full =
        Term::new(Config::default(), &Size { cols: 2, rows: 2 }, VoidListener);
    let mut parser: Processor = Processor::new();
    restore_checkpoint(
        &full,
        &mut restored_full,
        &mut parser,
        Config { scrolling_history: DEFAULT_HISTORY, ..Default::default() },
        VoidListener,
    )
    .unwrap();
    assert_eq!(restored_full.history_size(), ht.term().history_size());

    // Trimmed capture retains only requested 40 lines of history.
    let trimmed = ht.capture_checkpoint(Some(Scrollback::Lines(40)));
    let mut restored_trimmed =
        Term::new(Config::default(), &Size { cols: 2, rows: 2 }, VoidListener);
    let mut parser2: Processor = Processor::new();
    restore_checkpoint(
        &trimmed,
        &mut restored_trimmed,
        &mut parser2,
        Config { scrolling_history: DEFAULT_HISTORY, ..Default::default() },
        VoidListener,
    )
    .unwrap();
    assert_eq!(restored_trimmed.history_size(), 40);
}

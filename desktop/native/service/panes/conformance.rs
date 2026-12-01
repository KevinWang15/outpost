//! A restored checkpoint makes the same native screen as the former Node helper
//! made of it. The fixtures in desktop/tests/fixtures/restore hold checkpoints of
//! sample terminals, taken with the real shared/terminalCheckpoint writer, and the
//! events the former Node helper sent for them (desktop/tests/fixtures/restore/generate.ts).
//! Both event lists go to a native terminal as a pane applies them, and the
//! terminals must then match: both buffers, attributes, cursors, modes, margins,
//! tab stops and colors.
use super::{
    Events, Shared,
    rendering::{Done, Rendering},
};
use crate::service::{Outbox, types::Scrollback};
use alacritty_terminal::{
    event::EventListener,
    grid::{Cursor, Dimensions},
    index::{Column, Line, Point},
    term::{
        Config, Term, TermMode,
        cell::{Cell, Hyperlink},
    },
    vte::ansi::{Processor, Rgb},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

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

#[derive(Clone, Copy)]
struct Quiet;

impl EventListener for Quiet {}

/// A native terminal as a remote pane drives it from its events (`Pane::reset`,
/// `feed`, `restore_links` and `restore_cursor` in native/terminal).
struct Screen {
    term: Term<Quiet>,
    parser: Processor,
}

impl Screen {
    fn new(events: &[Value]) -> Self {
        let mut screen = Self { term: Self::term(2, 2), parser: Processor::new() };
        for event in events {
            screen.apply(event);
        }
        screen
    }

    fn term(cols: usize, rows: usize) -> Term<Quiet> {
        let config = Config { scrolling_history: crate::terminal::DEFAULT_HISTORY, ..Default::default() };
        Term::new(config, &Size { cols, rows }, Quiet)
    }

    fn apply(&mut self, event: &Value) {
        match event["event"].as_str().unwrap_or_default() {
            "reset" => {
                let size = |key: &str| event[key].as_u64().unwrap() as usize;
                self.term = Self::term(size("cols"), size("rows"));
                self.parser = Processor::new();
            }
            "output" => {
                let bytes = STANDARD.decode(event["data"].as_str().unwrap()).unwrap();
                self.parser.advance(&mut self.term, &bytes);
            }
            "links" => {
                for cell in event["cells"].as_array().unwrap() {
                    let (line, col) = (cell[0].as_i64().unwrap(), cell[1].as_u64().unwrap() as usize);
                    let link = Hyperlink::new(cell[2].as_str(), cell[3].as_str().unwrap().into());
                    if line >= -(self.term.history_size() as i64)
                        && line < self.term.screen_lines() as i64
                        && col < self.term.columns()
                    {
                        self.term.grid_mut()[Line(line as i32)][Column(col)].set_hyperlink(Some(link));
                    }
                }
            }
            "cursor" => {
                let (x, y) = (event["x"].as_u64().unwrap_or(0), event["y"].as_u64().unwrap_or(0));
                let (cols, rows) = (self.term.columns() as u64, self.term.screen_lines() as u64);
                let cursor = &mut self.term.grid_mut().cursor;
                cursor.point = Point::new(Line(y.min(rows - 1) as i32), Column(x.min(cols - 1) as usize));
                cursor.input_needs_wrap = x >= cols;
            }
            "barrier" => {}
            other => panic!("a restore sends no {other} event"),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    /// Everything a person or a program can see of the active buffer.
    fn snapshot(&self) -> Snapshot {
        let grid = self.term.grid();
        let history = self.term.history_size() as i32;
        let lines = (-history..self.term.screen_lines() as i32)
            .map(|line| (0..self.term.columns()).map(|col| grid[Line(line)][Column(col)].clone()).collect())
            .collect();
        Snapshot {
            mode: *self.term.mode(),
            lines,
            cursor: grid.cursor.clone(),
            saved: grid.saved_cursor.clone(),
            colors: (0..269).map(|i| self.term.colors()[i]).collect(),
        }
    }
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    mode: TermMode,
    lines: Vec<Vec<Cell>>,
    cursor: Cursor<Cell>,
    saved: Cursor<Cell>,
    colors: Vec<Option<Rgb>>,
}

struct Fixture {
    name: String,
    scrollback: Option<Scrollback>,
    parts: Vec<Value>,
    events: Vec<Value>,
}

fn fixtures() -> Vec<Fixture> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/restore");
    let mut fixtures: Vec<Fixture> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .map(|path| {
            let fixture: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            Fixture {
                name: path.file_stem().unwrap().to_string_lossy().into_owned(),
                scrollback: serde_json::from_value(fixture["scrollback"].clone()).unwrap(),
                parts: fixture["parts"].as_array().unwrap().clone(),
                events: fixture["events"].as_array().unwrap().clone(),
            }
        })
        .collect();
    fixtures.sort_by(|a, b| a.name.cmp(&b.name));
    assert!(fixtures.len() >= 10, "the restore fixtures are in {}", dir.display());
    fixtures
}

/// The events this port sends for a fixture's checkpoint.
fn restore(fixture: &Fixture) -> Vec<Value> {
    let (sender, received) = async_channel::unbounded();
    let shared = Arc::new(Shared { open: true.into(), connection: 1.into() });
    let mut rendering = Rendering::new(Events { pane: 1, outbox: Outbox::new(sender), shared });
    rendering.begin(fixture.scrollback);
    for part in &fixture.parts {
        let message = json!({ "type": "restore", "checkpoint": part });
        let done = Done::Rendered { attempt: 1, length: 0 };
        if let Err(reason) = rendering.restore(message.as_object().unwrap(), done) {
            panic!("{}: {reason}", fixture.name);
        }
    }
    rendering.flush(Done::Ready { attempt: 1 }).unwrap();
    std::iter::from_fn(|| received.try_recv().ok()).collect()
}

/// Exercises what a snapshot cannot see: the saved cursor's charset and rendition,
/// tab stops and scroll margins.
fn probe(cols: usize, rows: usize) -> Vec<u8> {
    let mut probe = String::from("\x1b8saved\x1b[?6l\x1b[0m\x1b[1;1H");
    probe += &"\t|".repeat(cols);
    probe += "\x1b[1;1H";
    probe += &"\n".repeat(rows * 2);
    probe += "end\x1b[2;1H\x1bMup";
    probe.into_bytes()
}

fn same_screens(name: &str, helper: &mut Screen, port: &mut Screen) {
    assert_eq!(helper.snapshot(), port.snapshot(), "{name}: the restored screens differ");
    let (cols, rows) = (helper.term.columns(), helper.term.screen_lines());
    helper.feed(&probe(cols, rows));
    port.feed(&probe(cols, rows));
    assert_eq!(helper.snapshot(), port.snapshot(), "{name}: the restored terminals behave differently");
}

#[test]
fn restored_screens_match_the_former_helper() {
    for fixture in fixtures() {
        let ours = restore(&fixture);
        let (mut helper, mut port) = (Screen::new(&fixture.events), Screen::new(&ours));
        let alternate = helper.term.mode().contains(TermMode::ALT_SCREEN);
        same_screens(&fixture.name, &mut helper, &mut port);
        if alternate {
            helper.term.swap_alt();
            port.term.swap_alt();
            same_screens(&format!("{} (normal buffer)", fixture.name), &mut helper, &mut port);
        }
    }
}

#[test]
fn restore_events_match_the_former_helper_byte_for_byte() {
    let without_seq = |events: &[Value]| -> Vec<Value> {
        events
            .iter()
            .map(|event| {
                let mut event = event.clone();
                if event.get("seq").is_some() {
                    event["seq"] = 0.into();
                }
                event
            })
            .collect()
    };
    for fixture in fixtures() {
        assert_eq!(without_seq(&restore(&fixture)), without_seq(&fixture.events), "{}", fixture.name);
    }
}

#[test]
fn a_restore_shows_the_session_s_screen() {
    let fixtures = fixtures();
    let fixture = |name: &str| fixtures.iter().find(|f| f.name == name).unwrap();
    let text = |screen: &Screen, line: i32| -> String {
        let row = &screen.term.grid()[Line(line)];
        (0..screen.term.columns()).map(|col| row[Column(col)].c).collect::<String>().trim_end().to_owned()
    };
    let wide = Screen::new(&restore(fixture("wide")));
    assert_eq!(text(&wide, 0), "wide 界  chars 中 文 字", "wide characters take two cells");
    let links = Screen::new(&restore(fixture("alternateLinks")));
    assert!(links.term.mode().contains(TermMode::ALT_SCREEN | TermMode::SGR_MOUSE));
    let link = links.term.grid()[Line(1)][Column(0)].hyperlink().unwrap();
    assert_eq!(link.uri(), "https://example.com/test");
    let scrollback = Screen::new(&restore(fixture("scrollback")));
    assert_eq!(scrollback.term.history_size(), 40, "the history the pane asked for");
    assert!(text(&scrollback, -40).starts_with("line 40"));
}

//! Checkpoint v1 restore conformance through Desktop's `Rendering` pipeline into `alacritty_terminal`.
//!
//! Captures rich terminal states with `outpost_vt::capture_checkpoint`, pipes them through
//! `panes::rendering::Rendering`, and applies the resulting typed `ServiceEvent::Checkpoint`
//! stream with `outpost_vt::CheckpointApplier` — asserting bit-for-bit equality of both
//! normal and alternate buffers, attributes, colors, links, cursors, saved cursors, tab stops,
//! scroll margins, and post-restore behavior.
use super::{
    Events, Shared,
    rendering::{Done, Rendering},
};
use crate::service::{Outbox, ServiceEvent};
use alacritty_terminal::{
    event::EventListener,
    grid::{Cursor, Dimensions},
    index::{Column, Line},
    term::{Config, Term, TermMode, cell::Cell},
    vte::ansi::{Processor, Rgb},
};
use outpost_vt::{CheckpointApplier, capture_checkpoint};
use std::sync::Arc;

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

#[derive(Debug, PartialEq)]
struct Snapshot {
    mode: TermMode,
    lines: Vec<Vec<Cell>>,
    cursor: Cursor<Cell>,
    saved: Cursor<Cell>,
    colors: Vec<Option<Rgb>>,
}

fn new_term(cols: usize, rows: usize, history: usize) -> Term<Quiet> {
    let config = Config { scrolling_history: history, ..Default::default() };
    Term::new(config, &Size { cols, rows }, Quiet)
}

fn snapshot(term: &Term<Quiet>) -> Snapshot {
    let grid = term.grid();
    let history = term.history_size() as i32;
    let lines = (-history..term.screen_lines() as i32)
        .map(|line| {
            (0..term.columns())
                .map(|col| grid[Line(line)][Column(col)].clone())
                .collect()
        })
        .collect();
    Snapshot {
        mode: *term.mode(),
        lines,
        cursor: grid.cursor.clone(),
        saved: grid.saved_cursor.clone(),
        colors: (0..269).map(|i| term.colors()[i]).collect(),
    }
}

fn probe(cols: usize, rows: usize) -> Vec<u8> {
    let mut probe = String::from("\x1b8saved\x1b[?6l\x1b[0m\x1b[1;1H");
    probe += &"\t|".repeat(cols);
    probe += "\x1b[1;1H";
    probe += &"\n".repeat(rows * 2);
    probe += "end\x1b[2;1H\x1bMup";
    probe.into_bytes()
}

fn roundtrip_through_rendering(source: &Term<Quiet>, max_scrollback: usize) -> (Term<Quiet>, Processor, bool) {
    let parts = capture_checkpoint(source, max_scrollback);
    let (sender, received) = async_channel::unbounded();
    let shared = Arc::new(Shared { open: true.into(), connection: 1.into() });
    let mut rendering = Rendering::new(Events { pane: 1, outbox: Outbox::new(sender), shared });
    rendering.begin();
    for part in parts {
        rendering
            .restore_checkpoint(part, Done::Rendered { attempt: 1, length: 0 })
            .expect("valid checkpoint part");
    }
    rendering.flush(Done::Ready { attempt: 1 }).expect("flush after end");

    let mut term = new_term(2, 2, max_scrollback);
    let mut parser: Processor = Processor::new();
    let mut applier = CheckpointApplier::default();
    let config = Config { scrolling_history: max_scrollback, ..Default::default() };
    while let Ok(event) = received.try_recv() {
        match event {
            ServiceEvent::Checkpoint { part, .. } => {
                applier
                    .apply(&part, &mut term, &mut parser, config.clone(), || Quiet)
                    .expect("apply checkpoint part");
            }
            ServiceEvent::Barrier { .. } => {}
            other => panic!("unexpected event during checkpoint restore: {other:?}"),
        }
    }
    (term, parser, applier.seen_inline_images())
}

fn assert_scenario(name: &str, cols: usize, rows: usize, max_scrollback: usize, stream: &[u8]) {
    let mut orig = new_term(cols, rows, max_scrollback);
    let mut orig_parser: Processor = Processor::new();
    orig_parser.advance(&mut orig, stream);

    let (mut restored, mut restored_parser, _) = roundtrip_through_rendering(&orig, max_scrollback);
    assert_eq!(snapshot(&orig), snapshot(&restored), "{name}: restored active screen differs");

    let alt = orig.mode().contains(TermMode::ALT_SCREEN);
    let p = probe(cols, rows);
    orig_parser.advance(&mut orig, &p);
    restored_parser.advance(&mut restored, &p);
    assert_eq!(snapshot(&orig), snapshot(&restored), "{name}: post-restore behavior differs");

    if alt {
        let mut orig2 = new_term(cols, rows, max_scrollback);
        let mut op2: Processor = Processor::new();
        op2.advance(&mut orig2, stream);
        let (mut rest2, mut rp2, _) = roundtrip_through_rendering(&orig2, max_scrollback);
        orig2.swap_alt();
        rest2.swap_alt();
        assert_eq!(snapshot(&orig2), snapshot(&rest2), "{name}: normal buffer under alt differs");
        op2.advance(&mut orig2, &p);
        rp2.advance(&mut rest2, &p);
        assert_eq!(snapshot(&orig2), snapshot(&rest2), "{name}: normal buffer behavior differs");
    }
}

#[test]
fn checkpoint_v1_through_rendering_matches_live_terminal_across_scenarios() {
    assert_scenario("empty", 40, 10, 100, b"");
    assert_scenario(
        "attributes_and_colors",
        40,
        10,
        100,
        b"\x1b[1;3;4:3;38;2;255;128;64;48;5;236;58;2;0;200;255mStyled\x1b[0m plain",
    );
    assert_scenario(
        "wide_and_wraps",
        20,
        8,
        100,
        "wide 界 chars 中文字 1234567890ABCDEFGHIJwrap!".as_bytes(),
    );
    assert_scenario(
        "scrollback_trimmed",
        30,
        5,
        25,
        (0..60).map(|i| format!("line {i:03}\r\n")).collect::<String>().as_bytes(),
    );
    assert_scenario(
        "links_and_alternate",
        40,
        10,
        100,
        b"normal \x1b]8;id=1;https://example.com/norm\x07link\x1b]8;;\x07\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[2;1H\x1b]8;id=2;https://example.com/alt\x07alt\x1b]8;;\x07",
    );
    assert_scenario(
        "origin_margins_tabs_palette_saved",
        30,
        10,
        100,
        b"\x1b]4;1;rgb:11/22/33\x07\x1b[3g\x1b[1;6H\x1bH\x1b[1;15H\x1bH\x1b[2;8r\x1b[3;4H\x1b[32m\x1b7\x1b[?6h\x1b[2;3Hinside",
    );
    assert_scenario("pending_wrap", 10, 5, 100, b"1234567890");

    // Verify inline image tile detection during Checkpoint v1 restore.
    let mut img_term = new_term(30, 8, 100);
    let mut parser: Processor = Processor::new();
    parser.advance(
        &mut img_term,
        b"\x1b]8;;outpost-image:0123456789abcdef0123456789abcdef/0/0/2/1\x07  \x1b]8;;\x07",
    );
    let (_, _, seen_images) = roundtrip_through_rendering(&img_term, 100);
    assert!(seen_images, "CheckpointApplier detects inline image tiles during restore");
}

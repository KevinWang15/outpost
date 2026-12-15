use super::{
    plan_draw_runs,
    stream::{SizeHint, Source, TerminalStream, Viewer},
};
use alacritty_terminal::{
    event::VoidListener,
    index::{Column, Line, Point as CellPoint, Side},
    selection::{Selection, SelectionType},
    term::{Config, Term},
};
use outpost_vt::{capture_checkpoint, colors};

#[test]
fn only_complete_cells_in_a_valid_layout_can_resize_the_terminal() {
    use super::grid_size;
    assert_eq!(grid_size(51.17, 41.8), Some((51, 41)));
    assert_eq!(grid_size(99.99, 15.), Some((99, 15)));
    assert_eq!(grid_size(900., 301.), Some((400, 200)));
    assert_eq!(grid_size(1.99, 24.), None);
    assert_eq!(grid_size(51., 0.), None);
    assert_eq!(grid_size(f32::NAN, 33.), None);
    assert_eq!(grid_size(100., f32::INFINITY), None);
}

fn term_with(bytes: &[u8], cols: u16, rows: u16) -> Term<VoidListener> {
    let mut term = Term::new(Config::default(), &SizeHint { cols, rows }, VoidListener);
    TerminalStream::default().feed(&mut term, bytes, Source::Remote, |_, _| {});
    term
}

#[test]
fn non_ascii_fallback_and_combining_glyphs_stay_isolated_from_ascii_runs() {
    let term = term_with("🖼 Image: Cute Cat → /root/.gemini".as_bytes(), 60, 4);
    let (_, glyphs) = plan_draw_runs(term.renderable_content(), false, &[], None, 4);
    let summary: Vec<(usize, usize, bool, &str)> = glyphs
        .iter()
        .map(|r| (r.col, r.width, r.isolated, r.text.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (0, 1, true, "🖼"),
            (2, 15, false, "Image: Cute Cat"),
            (18, 1, true, "→"),
            (20, 13, false, "/root/.gemini"),
        ]
    );

    // Combining marks / VS16 must break both before and after the cluster.
    let term = term_with("ab⚠\u{fe0f}cd".as_bytes(), 20, 2);
    let (_, glyphs) = plan_draw_runs(term.renderable_content(), false, &[], None, 2);
    let summary: Vec<(usize, usize, bool, &str)> = glyphs
        .iter()
        .map(|r| (r.col, r.width, r.isolated, r.text.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (0, 2, false, "ab"),
            (2, 1, true, "⚠\u{fe0f}"),
            (3, 2, false, "cd"),
        ]
    );
}

#[test]
fn selection_merges_into_single_background_and_does_not_shift_adjacent_text() {
    let mut term = term_with("🖼 Image: Cute Cat → /root".as_bytes(), 60, 4);
    let mut sel = Selection::new(
        SelectionType::Simple,
        CellPoint::new(Line(0), Column(3)),
        Side::Left,
    );
    sel.update(CellPoint::new(Line(0), Column(19)), Side::Right);
    term.selection = Some(sel);

    let (bgs, glyphs) = plan_draw_runs(term.renderable_content(), false, &[], None, 4);
    assert_eq!(bgs.len(), 1);
    assert_eq!(bgs[0].col, 3);
    assert_eq!(bgs[0].width, 17);
    assert_eq!(bgs[0].color, 0x2b4c7e);

    // 'I' at col 2 stays anchored at col 2 instead of drifting under the selection at col 3.
    assert_eq!(glyphs[0].col, 0);
    assert_eq!(glyphs[0].text, "🖼");
    assert_eq!(glyphs[1].col, 2);
    assert_eq!(glyphs[1].text, "Image: Cute Cat");
}

#[test]
fn focused_block_cursor_on_wide_char_covers_both_columns() {
    let mut term = term_with("中a".as_bytes(), 20, 2);
    // Alacritty normalizes a cursor on a wide-char spacer back to the wide cell.
    term.grid_mut().cursor.point = CellPoint::new(Line(0), Column(1));
    let (bgs, glyphs) = plan_draw_runs(term.renderable_content(), true, &[], None, 2);
    assert_eq!(bgs.len(), 1);
    assert_eq!(bgs[0].col, 0);
    assert_eq!(bgs[0].width, 2);
    assert_eq!(bgs[0].color, colors::FG);
    assert_eq!(glyphs[0].col, 0);
    assert_eq!(glyphs[0].width, 2);
    assert_eq!(glyphs[0].ink.fg, colors::BG);
    assert_eq!(glyphs[1].col, 2);
    assert_eq!(glyphs[1].text, "a");
}

const PLACE: &[u8] = b"\x1b]7502;0123456789abcdef0123456789abcdef;6;3;fixed\x07";

#[test]
fn synchronized_redraw_after_a_resize_waits_for_the_end_marker() {
    let snapshot = capture_checkpoint(&term_with(b"old", 285, 62), 0);
    let mut viewer = Viewer::restore(&snapshot).unwrap();
    viewer.geometry(60, 50);
    let first = CellPoint::new(Line(0), Column(0));
    viewer.output(b"\x1b[?2026h\x1b[Hnew\x1b[?20");
    assert_eq!(viewer.term().grid()[first].c, 'o');
    viewer.output(b"26l");
    assert_eq!(viewer.term().grid()[first].c, 'n');
    viewer.output(b"!");
    assert_eq!(viewer.term().grid()[Line(0)][Column(3)].c, '!');
}

#[test]
fn only_remote_placements_use_machine_image_ids() {
    for source in [Source::Local, Source::Remote] {
        let mut term = term_with(b"", 80, 24);
        let mut stream = TerminalStream::default();
        stream.feed(&mut term, b"\x1b[?2026h\x1b[5;9H", source, |_, _| {});
        for byte in PLACE {
            stream.feed(&mut term, &[*byte], source, |_, _| {});
        }
        let images = stream.visible_images(&term);
        if source == Source::Remote {
            assert_eq!(images.len(), 3);
            assert_eq!((images[0].row, images[0].start), (4, 8));
        } else {
            assert!(!stream.has_images());
            assert!(images.is_empty());
        }
    }
}

#[test]
fn kitty_callback_observes_the_cursor_before_following_text() {
    let mut term = term_with(b"", 80, 24);
    let mut cursor = None;
    TerminalStream::default().feed(
        &mut term,
        b"\x1b[?2026h\x1b[2;5H\x1b_Ga=d,d=A\x1b\\xyz",
        Source::Local,
        |term, frame| {
            assert_eq!(frame, b"a=d,d=A");
            cursor = Some(term.grid().cursor.point);
        },
    );
    assert_eq!(cursor, Some(CellPoint::new(Line(1), Column(4))));
    assert_eq!(term.grid().cursor.point, CellPoint::new(Line(1), Column(7)));
}

#[test]
fn incremental_and_atomic_restore_keep_the_same_tiles_and_clear_partial_frames() {
    let snapshot = capture_checkpoint(&term_with(PLACE, 32, 8), 0);
    let mut term = term_with(b"old", 80, 24);
    let mut stream = TerminalStream::default();
    stream.feed(
        &mut term,
        b"\x1b]7502;unfinished",
        Source::Remote,
        |_, _| {},
    );
    for part in &snapshot {
        stream
            .apply_checkpoint(&mut term, part, Config::default(), VoidListener)
            .unwrap();
    }
    let mut viewer = Viewer::restore(&snapshot).unwrap();
    assert_eq!(viewer.visible_images().len(), 3);
    assert_eq!(stream.visible_images(&term), viewer.visible_images());
    let next = b"\x1b[8;1Hnew";
    stream.feed(&mut term, next, Source::Remote, |_, _| {});
    viewer.output(next);
    assert_eq!(term.grid()[Line(7)][Column(0)].c, 'n');
    assert_eq!(viewer.term().grid().cursor.point, term.grid().cursor.point);
}

#[test]
fn clipping_keeps_absolute_positions_and_the_visible_half_of_a_wide_cell() {
    let term = term_with("offscreen\r\nabc中defgh\r\nunused".as_bytes(), 180, 24);
    let (bgs, glyphs) = super::plan_visible_runs(
        term.renderable_content(),
        false,
        super::Highlights {
            matches: &[],
            active: None,
            palette: super::NEUTRAL_HIGHLIGHTS,
        },
        1..2,
        4..7,
    );
    assert!(bgs.is_empty());
    assert_eq!(glyphs.len(), 2);
    assert_eq!((glyphs[0].line, glyphs[0].col, glyphs[0].width), (1, 3, 2));
    assert_eq!(glyphs[0].text, "中");
    assert_eq!((glyphs[1].col, glyphs[1].text.as_str()), (5, "de"));
}

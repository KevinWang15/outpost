//! Authoritative headless VT emulator (`HeadlessTerm`) for `outpost-machine`.
//!
//! Wraps patched `alacritty_terminal::Term` with:
//! - Dynamic scrollback retention (`DEFAULT_SCROLLBACK` floor up to `MAX_HISTORY`),
//! - Stream-ordered OSC 7501 program-status query replies and report extraction,
//! - Local theme color query replies (OSC 4 / 10 / 11 / 12),
//! - Reference cell pixel size replies (CSI 14t via `Term`, CSI 16t intercepted in stream order),
//! - OSC 7502 inline image placement & removal + off-screen image reference scanning,
//! - Clear-preserving-cursor-line semantics matching live viewers,
//! - Atomic Checkpoint v1 capture.

use crate::checkpoint::capture_checkpoint;
use crate::colors::headless_resolve_index;
use crate::inline_image::{
    place_image_on_term, referenced_image_ids, remove_images_from_term, PlacementScanner,
    PlacementSegment, REFERENCE_CELL_HEIGHT, REFERENCE_CELL_WIDTH,
};
use crate::osc7501::{
    format_query_reply, Osc7501Event, Osc7501Scanner, Osc7501Segment, ProgramStatusReport,
};
use crate::sequences::Sequences;
use alacritty_terminal::event::{Event as AnsiEvent, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Line;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use outpost_protocol::osc::{placement_sequence, remove_image_sequence};
use outpost_protocol::terminal::{
    valid_terminal_size, Checkpoint, Scrollback, DEFAULT_SCROLLBACK, MAX_SCROLLBACK_LINES,
};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// Floor scrollback retained by `HeadlessTerm`.
pub const DEFAULT_HISTORY: usize = DEFAULT_SCROLLBACK as usize;
/// Upper bound safe for `alacritty_terminal`'s `i32` line indexing + viewport height.
pub const MAX_HISTORY: usize = i32::MAX as usize - 200;

/// Resolve a wire `Scrollback` value to a `usize` line limit for `Term`.
pub fn scrollback_to_lines(scrollback: Option<Scrollback>) -> usize {
    match scrollback {
        None => DEFAULT_HISTORY,
        Some(Scrollback::Lines(n)) => usize::try_from(n.min(MAX_SCROLLBACK_LINES)).unwrap_or(DEFAULT_HISTORY),
        Some(Scrollback::Unlimited) => MAX_HISTORY,
    }
}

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

#[derive(Clone, Default)]
struct EventQueue(Arc<Mutex<Vec<AnsiEvent>>>);

impl EventListener for EventQueue {
    fn send_event(&self, event: AnsiEvent) {
        if let Ok(mut guard) = self.0.lock() {
            guard.push(event);
        }
    }
}

/// Output produced by feeding raw PTY bytes into `HeadlessTerm`.
#[derive(Debug, Default)]
pub struct HeadlessFeedOutput {
    /// Bytes to broadcast to attached terminal viewers (OSC 7501 stripped; complete VT sequences).
    pub viewer_bytes: Vec<u8>,
    /// Terminal query replies to write back to the PTY in exact stream order.
    pub pty_replies: Vec<Vec<u8>>,
    /// OSC 7501 program-status reports observed in this chunk.
    pub status_reports: Vec<ProgramStatusReport>,
}

/// Authoritative machine-side VT emulator.
pub struct HeadlessTerm {
    term: Term<EventQueue>,
    parser: Processor,
    events: EventQueue,
    sequences: Sequences,
    osc7501: Osc7501Scanner,
    placements: PlacementScanner,
    scrollback: usize,
}

impl HeadlessTerm {
    pub fn new(cols: u16, rows: u16, scrollback: Option<Scrollback>) -> Self {
        let cols = cols.clamp(2, 400);
        let rows = rows.clamp(2, 200);
        let history = DEFAULT_HISTORY.max(scrollback_to_lines(scrollback));
        let events = EventQueue::default();
        let config = Config { scrolling_history: history, ..Default::default() };
        let term = Term::new(
            config,
            &Size { cols: usize::from(cols), rows: usize::from(rows) },
            events.clone(),
        );
        Self {
            term,
            parser: Processor::new(),
            events,
            sequences: Sequences::default(),
            osc7501: Osc7501Scanner::default(),
            placements: PlacementScanner::default(),
            scrollback: history,
        }
    }

    pub fn cols(&self) -> u16 {
        self.term.columns() as u16
    }

    pub fn rows(&self) -> u16 {
        self.term.screen_lines() as u16
    }

    pub fn scrollback(&self) -> usize {
        self.scrollback
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    pub fn term(&self) -> &Term<impl EventListener> {
        &self.term
    }

    pub fn set_scrollback(&mut self, lines: usize) {
        let clamped = lines.clamp(DEFAULT_HISTORY, MAX_HISTORY);
        if clamped == self.scrollback {
            return;
        }
        self.scrollback = clamped;
        self.term.set_options(Config { scrolling_history: clamped, ..Default::default() });
    }

    pub fn ensure_scrollback(&mut self, scrollback: Option<Scrollback>) {
        let requested = scrollback_to_lines(scrollback);
        if requested > self.scrollback {
            self.set_scrollback(requested);
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> bool {
        if !valid_terminal_size(cols, rows) {
            return false;
        }
        if cols == self.cols() && rows == self.rows() {
            return false;
        }
        self.term.resize(Size { cols: usize::from(cols), rows: usize::from(rows) });
        true
    }

    /// Clear the active screen & scrollback while preserving the cursor row (at line 0) and
    /// cursor column, matching `clearTerminal()` in live viewers.
    pub fn clear(&mut self) {
        let saved = self.term.grid().cursor.clone();
        let mut line = self.term.grid()[saved.point.line].clone();
        let cols = self.term.columns();
        if cols > 0 {
            line[alacritty_terminal::index::Column(cols - 1)].flags.remove(Flags::WRAPLINE);
        }
        self.parser.advance(&mut self.term, b"\x1b[2J\x1b[3J\x1b[H");
        if let Ok(mut guard) = self.events.0.lock() {
            guard.clear();
        }
        self.term.grid_mut()[Line(0)] = line;
        self.term.grid_mut().cursor.point.column = saved.point.column;
        self.term.grid_mut().cursor.input_needs_wrap = saved.input_needs_wrap;
        self.term.selection = None;
    }

    /// Frame raw PTY bytes into complete UTF-8 / VT sequences.
    /// Call this BEFORE an inline-image rewriter so iTerm2/Kitty sequences arrive intact.
    pub fn frame_bytes(&mut self, raw: &[u8]) -> String {
        self.sequences.feed(raw)
    }

    /// Process framed bytes (after optional iTerm2/Kitty -> OSC 7502 rewriting):
    /// answers OSC 7501 `?`, CSI 16t, CSI 14t, DA1/DA2, DSR, OSC 4/10/11/12 in stream order,
    /// updates the authoritative VT grid + OSC 7502 image placements, and returns viewer bytes.
    pub fn process_framed(&mut self, framed: &[u8]) -> HeadlessFeedOutput {
        let mut out = HeadlessFeedOutput::default();
        if framed.is_empty() {
            return out;
        }
        match self.osc7501.scan_ordered(framed) {
            None => {
                self.feed_without_7501(framed, &mut out);
            }
            Some(segments) => {
                for seg in segments {
                    match seg {
                        Osc7501Segment::Bytes(bytes) => {
                            self.feed_without_7501(&bytes, &mut out);
                        }
                        Osc7501Segment::Event(Osc7501Event::Query { bel }) => {
                            out.pty_replies.push(format_query_reply(bel));
                        }
                        Osc7501Segment::Event(Osc7501Event::Report(report)) => {
                            out.status_reports.push(report);
                        }
                    }
                }
            }
        }
        out
    }

    /// Convenience method: frames raw PTY bytes and processes them in one call.
    pub fn feed_raw(&mut self, raw: &[u8]) -> HeadlessFeedOutput {
        let framed = self.frame_bytes(raw);
        self.process_framed(framed.as_bytes())
    }

    fn feed_without_7501(&mut self, bytes: &[u8], out: &mut HeadlessFeedOutput) {
        for segment in self.placements.scan(bytes) {
            match segment {
                PlacementSegment::Bytes(chunk) => {
                    self.advance_with_csi16t(&chunk, &mut out.pty_replies);
                    out.viewer_bytes.extend_from_slice(&chunk);
                }
                PlacementSegment::Place(placement) => {
                    if self.parser.sync_bytes_count() > 0 {
                        self.parser.stop_sync(&mut self.term);
                    }
                    place_image_on_term(&mut self.term, &placement);
                    out.viewer_bytes.extend_from_slice(placement_sequence(&placement).as_bytes());
                }
                PlacementSegment::Remove(remove) => {
                    if self.parser.sync_bytes_count() > 0 {
                        self.parser.stop_sync(&mut self.term);
                    }
                    remove_images_from_term(&mut self.term, &remove);
                    out.viewer_bytes
                        .extend_from_slice(remove_image_sequence(&remove).as_bytes());
                }
                PlacementSegment::Kitty(frame) => {
                    // Preserve any un-rewritten Kitty frame verbatim for viewers.
                    out.viewer_bytes.extend_from_slice(b"\x1b_G");
                    out.viewer_bytes.extend_from_slice(&frame);
                    out.viewer_bytes.extend_from_slice(b"\x1b\\");
                }
            }
        }
    }

    /// Feed bytes into `alacritty_terminal`, intercepting `CSI 16 t` (cell pixel size query,
    /// which `vte` does not handle) in stream order while draining all `alacritty_terminal`
    /// replies (`PtyWrite`, `ColorRequest`, `TextAreaSizeRequest`).
    fn advance_with_csi16t(&mut self, bytes: &[u8], replies: &mut Vec<Vec<u8>>) {
        const CSI_16T: &[u8] = b"\x1b[16t";
        let mut rest = bytes;
        while !rest.is_empty() {
            if let Some(pos) = find_subslice(rest, CSI_16T) {
                if pos > 0 {
                    self.parser.advance(&mut self.term, &rest[..pos]);
                    self.drain_events(replies);
                }
                replies.push(
                    format!("\x1b[6;{REFERENCE_CELL_HEIGHT};{REFERENCE_CELL_WIDTH}t").into_bytes(),
                );
                rest = &rest[pos + CSI_16T.len()..];
            } else {
                self.parser.advance(&mut self.term, rest);
                self.drain_events(replies);
                break;
            }
        }
    }

    fn drain_events(&mut self, replies: &mut Vec<Vec<u8>>) {
        let events = match self.events.0.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(_) => Vec::new(),
        };
        for ev in events {
            match ev {
                AnsiEvent::PtyWrite(text) => replies.push(text.into_bytes()),
                AnsiEvent::ColorRequest(index, format_reply) => {
                    let rgb = headless_resolve_index(index, self.term.colors());
                    replies.push(format_reply(rgb).into_bytes());
                }
                AnsiEvent::TextAreaSizeRequest(format_reply) => {
                    let reply = format_reply(WindowSize {
                        num_cols: self.cols(),
                        num_lines: self.rows(),
                        cell_width: REFERENCE_CELL_WIDTH,
                        cell_height: REFERENCE_CELL_HEIGHT,
                    });
                    replies.push(reply.into_bytes());
                }
                _ => {}
            }
        }
    }

    /// Return every `outpost-image:` ID currently referenced anywhere in the active or inactive
    /// grid (including scrollback).
    pub fn referenced_inline_image_ids(&self) -> HashSet<String> {
        referenced_image_ids(&self.term)
    }

    /// Capture an atomic Checkpoint v1 stream retaining at most `max_scrollback` normal history
    /// rows.
    pub fn capture_checkpoint(&self, max_scrollback: Option<Scrollback>) -> Vec<Checkpoint> {
        capture_checkpoint(&self.term, scrollback_to_lines(max_scrollback))
    }

    /// Limit a single restore without shrinking the authoritative history or
    /// changing another viewer's restore. Scrollback belongs to the normal grid.
    pub fn capture_window(&mut self, retention: Option<Scrollback>, rows: u32) -> Vec<Checkpoint> {
        // A replacement viewer starts with an empty parser. Include even the
        // part of a synchronized update that arrived before this snapshot.
        if self.parser.sync_bytes_count() > 0 {
            self.parser.stop_sync(&mut self.term);
        }
        crate::checkpoint::capture_window(&self.term, scrollback_to_lines(retention), rows as usize)
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc7501::ProgramStatusState;

    #[test]
    fn window_includes_pending_synchronized_output_and_counts_only_retained_rows() {
        let mut ht = HeadlessTerm::new(40, 10, None);
        ht.feed_raw(&b"line\r\n".repeat(100));
        ht.feed_raw(b"\x1b[?2026hpending");
        let parts = ht.capture_window(Some(Scrollback::Lines(50)), 10);
        assert!(matches!(parts[0], Checkpoint::Begin { earlier_rows: Some(40), .. }));
        assert!(parts.iter().any(|p| matches!(p, Checkpoint::Data { data, .. } if data.contains("pending"))));
        ht.feed_raw(b" text\x1b[?2026l");
        let full = ht.capture_checkpoint(None);
        assert!(matches!(full[0], Checkpoint::Begin { earlier_rows: None, .. }));
        assert!(full.iter().any(|p| matches!(p, Checkpoint::Data { data, .. } if data.contains("pending text"))));
        assert_eq!(ht.term().history_size(), 91);
    }

    #[test]
    fn answers_color_cell_size_and_osc7501_queries_in_order() {
        let mut ht = HeadlessTerm::new(80, 24, None);
        // Set palette color 1 to #123456, then query color 1, bg (11), 16t, 14t, 7501 ?, and DA1.
        let out = ht.feed_raw(
            b"\x1b]4;1;rgb:12/34/56\x1b\\\x1b]4;1;?\x07\x1b]11;?\x1b\\\x1b[16t\x1b[14t\x1b]7501;?\x07\x1b[c\x1b]7501;state=working:app=claude\x1b\\",
        );
        assert_eq!(out.status_reports.len(), 1);
        assert_eq!(out.status_reports[0].state, ProgramStatusState::Working);
        assert_eq!(out.status_reports[0].app.as_deref(), Some("claude"));

        let joined: Vec<String> =
            out.pty_replies.iter().map(|r| String::from_utf8_lossy(r).into_owned()).collect();
        assert_eq!(joined.len(), 6, "got replies: {joined:?}");
        assert_eq!(joined[0], "\x1b]4;1;rgb:1212/3434/5656\x07");
        assert_eq!(joined[1], "\x1b]11;rgb:0f0f/1717/2a2a\x1b\\");
        assert_eq!(joined[2], "\x1b[6;18;9t");
        assert_eq!(joined[3], format!("\x1b[4;{};{}t", 24 * 18, 80 * 9));
        assert_eq!(
            joined[4],
            "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x07"
        );
        assert!(joined[5].starts_with("\x1b[?"));
        // Viewer output must not contain OSC 7501 sequences.
        assert!(!String::from_utf8_lossy(&out.viewer_bytes).contains("7501;"));
    }

    #[test]
    fn clear_preserves_cursor_line_and_drops_scrollback() {
        let mut ht = HeadlessTerm::new(20, 4, None);
        for i in 0..10 {
            ht.feed_raw(format!("line {i}\r\n").as_bytes());
        }
        ht.feed_raw(b"prompt> ");
        assert!(ht.term().history_size() > 0);
        ht.clear();
        assert_eq!(ht.term().history_size(), 0);
        let row0: String = (0..8)
            .map(|c| ht.term().grid()[Line(0)][alacritty_terminal::index::Column(c)].c)
            .collect();
        assert_eq!(row0, "prompt> ");
        assert_eq!(ht.term().grid().cursor.point.line, Line(0));
        assert_eq!(ht.term().grid().cursor.point.column.0, 8);
    }
}

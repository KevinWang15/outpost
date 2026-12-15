//! Ordered checkpoint and VT decoding for native viewers. The host owns its
//! listener, transport, and any actions taken in response to terminal events.
use alacritty_terminal::{
    event::{EventListener, VoidListener},
    grid::{Dimensions, Scroll},
    term::{Config, Term},
    vte::ansi::{Processor, Timeout},
};
use outpost_protocol::terminal::Checkpoint;
use outpost_vt::{
    CheckpointApplier, CheckpointError,
    inline_image::{
        ImageTileRun, PlacementScanner, PlacementSegment, place_image_on_term,
        remove_images_from_term, visible_image_runs,
    },
    osc7770::Osc7770Scanner,
    restore_checkpoint,
};

#[derive(Clone, Copy, Debug)]
pub struct SizeHint {
    pub cols: u16,
    pub rows: u16,
}

impl Dimensions for SizeHint {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}

/// Only remote output may reference image IDs stored on the machine.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Local,
    Remote,
}

// The viewer consumes an ordered stream and has no PTY timer loop. VTE only
// needs to know whether to buffer a synchronized redraw (DEC 2026) here.
// Its default handler also reads std::time::Instant, unavailable on web WASM.
#[derive(Default)]
struct SyncUpdate {
    pending: bool,
}

impl Timeout for SyncUpdate {
    fn set_timeout(&mut self, _: std::time::Duration) {
        self.pending = true;
    }

    fn clear_timeout(&mut self) {
        self.pending = false;
    }

    fn pending_timeout(&self) -> bool {
        self.pending
    }
}

/// Reset the whole stream alongside its grid when starting a new session.
#[derive(Default)]
pub struct TerminalStream {
    parser: Processor<SyncUpdate>,
    checkpoint: CheckpointApplier,
    placements: PlacementScanner,
    seen_images: bool,
}

impl TerminalStream {
    pub fn apply_checkpoint<E: EventListener>(
        &mut self,
        term: &mut Term<E>,
        part: &Checkpoint,
        config: Config,
        listener: E,
    ) -> Result<bool, CheckpointError> {
        let finished = self
            .checkpoint
            .apply(part, term, &mut self.parser, config, || listener)?;
        if matches!(part, Checkpoint::Begin { .. }) {
            self.placements.reset();
        }
        self.seen_images = self.checkpoint.seen_inline_images();
        Ok(finished)
    }

    /// Supply bytes after host-specific control filtering. Kitty graphics need
    /// the cursor at the frame boundary, before any subsequent text moves it.
    pub fn feed<E: EventListener>(
        &mut self,
        term: &mut Term<E>,
        bytes: &[u8],
        source: Source,
        mut kitty: impl FnMut(&Term<E>, &[u8]),
    ) {
        for segment in self.placements.scan(bytes) {
            match segment {
                PlacementSegment::Bytes(bytes) => {
                    self.parser.advance(term, &bytes);
                    continue;
                }
                PlacementSegment::Place(_) | PlacementSegment::Remove(_)
                    if source == Source::Local =>
                {
                    continue;
                }
                _ => {}
            }
            // Position graphics after buffered cursor motion in a synchronized update.
            if self.parser.sync_bytes_count() > 0 {
                self.parser.stop_sync(term);
            }
            match segment {
                PlacementSegment::Kitty(frame) => kitty(term, &frame),
                PlacementSegment::Place(placement) => {
                    place_image_on_term(term, &placement);
                    self.seen_images = true;
                }
                PlacementSegment::Remove(remove) if self.seen_images => {
                    remove_images_from_term(term, &remove);
                }
                _ => {}
            }
        }
    }

    pub fn has_images(&self) -> bool {
        self.seen_images
    }

    pub fn visible_images<E: EventListener>(&self, term: &Term<E>) -> Vec<ImageTileRun> {
        if self.seen_images {
            visible_image_runs(term)
        } else {
            Vec::new()
        }
    }
}

/// A remote viewer with no local PTY, desktop actions or query replies.
/// The machine has already answered terminal queries.
pub struct Viewer {
    term: Term<VoidListener>,
    stream: TerminalStream,
    controls: Osc7770Scanner,
}

impl Default for Viewer {
    fn default() -> Self {
        Self {
            term: Term::new(
                Config::default(),
                &SizeHint { cols: 2, rows: 2 },
                VoidListener,
            ),
            stream: TerminalStream::default(),
            controls: Osc7770Scanner::new(false),
        }
    }
}

impl Viewer {
    /// Apply one part to a fresh off-screen viewer. Only publish it on true.
    pub fn checkpoint(&mut self, part: &Checkpoint) -> Result<bool, CheckpointError> {
        self.checkpoint_with_history(part, None)
    }

    pub fn set_history(&mut self, lines: usize) {
        self.term.set_options(Config {
            scrolling_history: lines,
            ..Config::default()
        });
    }

    pub fn checkpoint_with_history(
        &mut self,
        part: &Checkpoint,
        lines: Option<usize>,
    ) -> Result<bool, CheckpointError> {
        let mut config = Config::default();
        if let Some(lines) = lines {
            config.scrolling_history = lines;
        }
        self.stream
            .apply_checkpoint(&mut self.term, part, config, VoidListener)
    }

    pub fn geometry(&mut self, cols: u16, rows: u16) {
        if outpost_protocol::terminal::valid_terminal_size(cols, rows) {
            self.term.resize(SizeHint { cols, rows });
        }
    }

    pub fn clear(&mut self) {
        let point = self.term.grid().cursor.point;
        let line = self.term.grid()[point.line].clone();
        self.output(b"\x1b[2J\x1b[3J\x1b[H");
        self.term.grid_mut()[alacritty_terminal::index::Line(0)] = line;
        self.term.grid_mut().cursor.point.column = point.column;
    }

    /// Build off-screen. On a failed restore the caller keeps its previous viewer.
    pub fn restore(parts: &[Checkpoint]) -> Result<Self, CheckpointError> {
        let mut term = Term::new(
            Config::default(),
            &SizeHint { cols: 2, rows: 2 },
            VoidListener,
        );
        let mut stream = TerminalStream::default();
        stream.seen_images = restore_checkpoint(
            parts,
            &mut term,
            &mut stream.parser,
            Config::default(),
            VoidListener,
        )?;
        Ok(Self {
            term,
            stream,
            controls: Osc7770Scanner::new(false),
        })
    }

    pub fn term(&self) -> &Term<VoidListener> {
        &self.term
    }

    pub fn bracketed_paste(&self) -> bool {
        self.term
            .mode()
            .contains(alacritty_terminal::term::TermMode::BRACKETED_PASTE)
    }

    pub fn output(&mut self, bytes: &[u8]) {
        let (filtered, _) = self.controls.scan(bytes);
        self.stream.feed(
            &mut self.term,
            filtered.as_deref().unwrap_or(bytes),
            Source::Remote,
            |_, _| {},
        );
    }

    pub fn visible_images(&self) -> Vec<ImageTileRun> {
        self.stream.visible_images(&self.term)
    }

    pub fn columns(&self) -> usize {
        self.term.columns()
    }

    pub fn rows(&self) -> usize {
        self.term.screen_lines()
    }

    pub fn history_size(&self) -> usize {
        self.term.history_size()
    }

    pub fn set_display_offset(&mut self, rows: usize) {
        let delta = rows.min(self.history_size()) as i32 - self.term.grid().display_offset() as i32;
        if delta != 0 {
            self.term.scroll_display(Scroll::Delta(delta));
        }
    }
}

//! Offline inputs for the renderer milestone. A compact typesetting example
//! and a captured Cargo test run both use a checkpoint followed by VT bytes.
use super::Viewer;
use outpost_protocol::terminal::{CHECKPOINT_VERSION, Checkpoint, CheckpointBuffer};

pub const IMAGE_ID: &str = "0123456789abcdef0123456789abcdef";
pub const ROWS: u16 = outpost_protocol::terminal::COMPACT_TERMINAL_SIZE.1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Example {
    Compact,
    Desktop,
}

impl Example {
    pub fn cols(self) -> u16 {
        match self {
            Self::Compact => outpost_protocol::terminal::COMPACT_TERMINAL_SIZE.0,
            Self::Desktop => 180,
        }
    }

    pub fn checkpoint(self) -> [Checkpoint; 3] {
        let command = match self {
            Self::Compact => "cargo test --color never",
            Self::Desktop => "cargo test -p outpost-mobile --lib",
        };
        // Leave scrollback to explore even when a tall phone expands the grid.
        let mut history = String::from("\x1b[90m$ sha256sum -c SHA256SUMS\r\n");
        for part in 1..=96 {
            history.push_str(&format!("release.part{part:03}: OK\r\n"));
        }
        history.push_str("$ pwd\r\n~/workspace\r\n$ rustc --version\r\nrustc 1.99.1\x1b[0m\r\n");
        let blank = "\r\n".repeat(usize::from(ROWS - 1));
        let mut data = format!(
            "{history}{blank}\x1b[H\x1b[1;97moutpost\x1b[0m  \x1b[90m~/workspace\x1b[0m\r\n{PROMPT}{command}\r\n\r\n"
        );
        if self == Self::Desktop {
            data.push_str(
                "\x1b[1;60H\x1b[90mColumn 60\x1b[1;120HColumn 120\x1b[1;171HColumn 180\x1b[0m",
            );
        }
        [
            Checkpoint::Begin {
                version: CHECKPOINT_VERSION,
                cols: self.cols(),
                rows: ROWS,
                alt_screen: false,
                title: None,
                earlier_rows: None,
            },
            Checkpoint::Data {
                buffer: CheckpointBuffer::Normal,
                data,
            },
            Checkpoint::End {
                footer: "\x1b[4;1H\x1b[?25h".into(),
            },
        ]
    }

    pub fn frames(self) -> &'static [&'static str] {
        match self {
            Self::Compact => COMPACT,
            Self::Desktop => DESKTOP,
        }
    }

    pub fn open(self) -> Viewer {
        Viewer::restore(&self.checkpoint()).expect("valid bundled terminal checkpoint")
    }
}

const BORDER: &str = "\x1b[90m╭────────────────────────────────────╮\r\n│\x1b[0m 你好，世界    🦀    cafe\u{301}\x1b[13;38H\x1b[90m│\r\n╰────────────────────────────────────╯\x1b[0m\r\n\r\n";
const IMAGE: &str = "\x1b]7502;0123456789abcdef0123456789abcdef;8;4;fixed\x07\x1b[17;11H\x1b[1mOutpost\x1b[0m\x1b[18;11H\x1b[90mInline image\x1b[0m\x1b[21;1H";
pub(crate) const PROMPT: &str = "\x1b[37m›\x1b[0m ";

const COMPACT: &[&str] = &[
    "\x1b[1;37m   Compiling\x1b[0m outpost-terminal-view\r\n",
    "\x1b[1;37m    Finished\x1b[0m test profile\r\n\r\n",
    "running 3 tests\r\n",
    "test cursor_position ... \x1b[37mok\x1b[0m\r\n",
    "test unicode_width ..... \x1b[37mok\x1b[0m\r\n",
    "test image_tiles ....... \x1b[37mok\x1b[0m\r\n\r\n",
    BORDER,
    IMAGE,
    "test result: \x1b[1;37mok\x1b[0m. 3 passed\r\n\r\n",
    PROMPT,
];

// Captured from cargo test -p outpost-mobile --lib -- --test-threads=1 --color always.
// Preserve the original SGR resets. The two intervening graphics exercise the
// same Unicode fallback and image path on a much wider terminal.
const DESKTOP: &[&str] = &[
    "running 5 tests\r\n",
    "test replay::tests::interrupted_checkpoint_does_not_replace_screen ... \x1b[37mok\x1b(B\x1b[m\r\n",
    "test replay::tests::replay_matches_machine_after_checkpoint_and_fragmented_live_bytes ... \x1b[37mok\x1b(B\x1b[m\r\n",
    "test viewport::tests::finger_pan_reaches_history_and_returns_to_the_same_cursor ... \x1b[37mok\x1b(B\x1b[m\r\n",
    "test viewport::tests::keyboard_tracks_the_live_bottom_unless_reading_history ... \x1b[37mok\x1b(B\x1b[m\r\n",
    "test viewport::tests::resizing_the_view_only_changes_its_bounds ... \x1b[37mok\x1b(B\x1b[m\r\n",
    "\r\n\r\n",
    BORDER,
    IMAGE,
    "test result: \x1b[37mok\x1b(B\x1b[m. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s\r\n",
    "\r\n",
    PROMPT,
];

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        grid::Dimensions,
        index::{Column, Line, Point},
    };
    use outpost_terminal_view::plan_draw_runs;
    use outpost_vt::{HeadlessTerm, inline_image::visible_image_runs};

    #[test]
    fn replay_matches_machine_after_checkpoint_and_fragmented_live_bytes() {
        for example in [Example::Compact, Example::Desktop] {
            let mut machine = HeadlessTerm::new(example.cols(), ROWS, None);
            let mut phone = example.open();
            for part in example.checkpoint() {
                match part {
                    Checkpoint::Data { data, .. } => {
                        machine.feed_raw(data.as_bytes());
                    }
                    Checkpoint::End { footer } => {
                        machine.feed_raw(footer.as_bytes());
                    }
                    _ => {}
                }
            }
            for frame in example.frames() {
                for byte in machine.feed_raw(frame.as_bytes()).viewer_bytes {
                    phone.output(&[byte]);
                }
                let desktop = machine.term().renderable_content();
                let viewer = phone.term().renderable_content();
                assert_eq!(desktop.cursor.point, viewer.cursor.point);
                assert_eq!(
                    plan_draw_runs(desktop, true, &[], None, ROWS as usize),
                    plan_draw_runs(viewer, true, &[], None, ROWS as usize)
                );
            }
            let restored = Viewer::restore(&machine.capture_checkpoint(None)).unwrap();
            assert_eq!(phone.term().columns(), example.cols() as usize);
            assert_eq!(
                phone.term().grid().cursor.point,
                Point::new(Line(22), Column(2))
            );
            let tiles = visible_image_runs(phone.term());
            assert_eq!(tiles.len(), 4);
            assert_eq!(tiles[0].tile.id, IMAGE_ID);
            assert_eq!(tiles, visible_image_runs(restored.term()));
            let (_, glyphs) =
                plan_draw_runs(phone.term().renderable_content(), true, &[], None, 24);
            for symbol in ["你", "🦀", "e\u{301}", "╭"] {
                assert!(glyphs.iter().any(|run| run.text == symbol), "{symbol}");
            }
        }
    }

    #[test]
    fn interrupted_checkpoint_does_not_replace_screen() {
        let parts = Example::Desktop.checkpoint();
        assert!(Viewer::restore(&parts[..2]).is_err());
        assert!(Viewer::restore(&parts[1..]).is_err());
        assert!(Viewer::restore(&parts).is_ok());
    }
}

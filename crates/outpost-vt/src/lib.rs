//! Shared VT emulator wrapper, OSC/Kitty scanners, and Checkpoint v1 capture/restore.

pub use alacritty_terminal;

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::term::{Config, Term, TermMode};
    use alacritty_terminal::vte::ansi::Processor;

    struct Size {
        cols: usize,
        lines: usize,
    }
    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.lines
        }
        fn screen_lines(&self) -> usize {
            self.lines
        }
        fn columns(&self) -> usize {
            self.cols
        }
    }

    #[test]
    fn patched_alacritty_terminal_exposes_checkpoint_state() {
        let mut term = Term::new(Config::default(), &Size { cols: 80, lines: 24 }, VoidListener);
        let mut processor: Processor = Processor::new();
        processor.advance(&mut term, b"\x1b]2;Outpost Title\x07\x1b[3;20rprimary\x1b[?1049h\x1b[Halt");

        assert!(term.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(term.title(), Some("Outpost Title"));
        assert_eq!(term.scroll_region().start.0, 2);
        assert_eq!(term.scroll_region().end.0, 20);
        assert_eq!(term.tab_stops(), vec![0, 8, 16, 24, 32, 40, 48, 56, 64, 72]);

        // Active grid has "alt", inactive grid retains "primary".
        let active_first: String = (0..3)
            .map(|c| term.grid()[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(c)].c)
            .collect();
        let inactive_first: String = (0..7)
            .map(|c| term.inactive_grid()[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(c)].c)
            .collect();
        assert_eq!(active_first, "alt");
        assert_eq!(inactive_first, "primary");
    }
}

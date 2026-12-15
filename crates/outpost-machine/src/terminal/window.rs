//! A viewer can ask for a small tail of the normal grid, then expand it
//! without reattaching, reclaiming focus or replaying a session's raw output.
use outpost_protocol::machine::TerminalWindow;
use outpost_protocol::terminal::{
    Checkpoint, MAX_SCROLLBACK_LINES, OUTPUT_WINDOW_BYTES, Scrollback,
};
use outpost_vt::headless::{HeadlessTerm, scrollback_to_lines};

const INITIAL_ROWS: u32 = 500;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Output {
    Send,
    SendAndProbe,
    Defer,
}

pub(super) struct Window {
    rows: u32,
    // None for recorded connections and viewers reading older history.
    in_flight: Option<usize>,
}

impl Window {
    pub(super) fn new(policy: TerminalWindow) -> Self {
        Self {
            rows: INITIAL_ROWS,
            in_flight: (policy == TerminalWindow::Adaptive).then_some(0),
        }
    }

    pub(super) fn capture(
        &self,
        term: &mut HeadlessTerm,
        retention: Option<Scrollback>,
    ) -> Vec<Checkpoint> {
        term.capture_window(retention, self.rows)
    }

    pub(super) fn expand(&mut self, lines: u32, retention: Option<Scrollback>) -> bool {
        let limit = (scrollback_to_lines(retention) as u32).min(MAX_SCROLLBACK_LINES);
        if limit <= self.rows {
            return false;
        }
        // The viewer's actual row count can shrink on a reflow. Always
        // make progress, and bound the sum of successive restores.
        self.rows = lines.max(self.rows.saturating_mul(2)).min(limit);
        self.in_flight = None;
        true
    }

    // Send an ordered marker to the broker once per window of live bytes. Allow
    // a second window in flight so a responsive viewer keeps streaming normally.
    pub(super) fn output(&mut self, len: usize) -> Output {
        let Some(bytes) = &mut self.in_flight else {
            return Output::Send;
        };
        let before = *bytes;
        *bytes = bytes.saturating_add(len);
        if *bytes > OUTPUT_WINDOW_BYTES * 2 {
            Output::Defer
        } else if before < OUTPUT_WINDOW_BYTES && *bytes >= OUTPUT_WINDOW_BYTES {
            Output::SendAndProbe
        } else {
            Output::Send
        }
    }

    /// A drain only replaces the display if output was actually deferred.
    pub(super) fn drain(&mut self) -> bool {
        self.in_flight
            .as_mut()
            .is_some_and(|bytes| std::mem::take(bytes) > OUTPUT_WINDOW_BYTES * 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lagging_direct_viewer_skips_output() {
        let mut fast = Window::new(TerminalWindow::Adaptive);
        let mut slow = Window::new(TerminalWindow::Adaptive);
        let mut recorded = Window::new(TerminalWindow::Lossless);
        let chunk = OUTPUT_WINDOW_BYTES / 4;
        for n in 1..=40 {
            assert_eq!(recorded.output(chunk), Output::Send);
            match fast.output(chunk) {
                Output::Send => {}
                Output::SendAndProbe => assert!(!fast.drain()),
                Output::Defer => panic!("responsive viewer missed output"),
            }
            let expected = match n {
                4 => Output::SendAndProbe,
                1..=8 => Output::Send,
                _ => Output::Defer,
            };
            assert_eq!(slow.output(chunk), expected);
        }
        assert!(slow.drain());
        assert!(!slow.drain());
        assert_eq!(slow.output(chunk), Output::Send);
    }

    #[test]
    fn expanding_after_reflow_makes_progress_and_respects_retention() {
        let mut window = Window::new(TerminalWindow::Adaptive);
        let retention = Some(Scrollback::Lines(1750));
        assert!(window.expand(400, retention));
        assert_eq!(window.rows, 1000);
        assert!(window.expand(4000, retention));
        assert_eq!(window.rows, 1750);
        assert!(!window.expand(4000, retention));
    }
}

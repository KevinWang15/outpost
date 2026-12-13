//! Search and touch selection read the local terminal. They never send PTY input.
use crate::Viewer;
use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point},
    term::search::RegexSearch,
};
use outpost_terminal_view::search::{SearchOptions, build_search_pattern, collect_search_matches};
use std::ops::RangeInclusive;

#[derive(Default)]
pub struct Inspection {
    pub matches: Vec<RangeInclusive<Point>>,
    index: usize,
    truncated: bool,
    pub reveal: bool,
    extending: bool,
}

impl Inspection {
    pub fn find(&mut self, viewer: &Viewer, query: &str, reset: bool) {
        let previous = self.current().map(|m| *m.start());
        *self = Self::default();
        let Some(pattern) = build_search_pattern(query, SearchOptions::default()) else {
            return;
        };
        let Ok(mut regex) = RegexSearch::new(&pattern) else {
            return;
        };
        (self.matches, self.truncated) = collect_search_matches(viewer.term(), &mut regex, false);
        self.index = if !reset && let Some(point) = previous {
            self.matches
                .partition_point(|m| *m.start() <= point)
                .saturating_sub(1)
        } else {
            self.matches.len().saturating_sub(1)
        };
        self.reveal = reset;
    }

    pub fn current(&self) -> Option<&RangeInclusive<Point>> {
        self.matches.get(self.index)
    }

    pub fn count(&self) -> String {
        let n = self.matches.len();
        if n == 0 {
            return "0".into();
        }
        format!(
            "{}/{}{}",
            self.index + 1,
            n,
            if self.truncated { "+" } else { "" }
        )
    }

    pub fn step(&mut self, next: bool) {
        let n = self.matches.len();
        if n == 0 {
            return;
        }
        self.index = (self.index + if next { 1 } else { n - 1 }) % n;
        self.reveal = true;
    }

    /// First tap selects one token. A second tap extends in either direction.
    pub fn select(&mut self, viewer: &Viewer, col: usize, row: i32) {
        let term = viewer.term();
        let line = Line(row - term.grid().display_offset() as i32);
        if line < term.topmost_line() || line > term.bottommost_line() || col >= term.columns() {
            return;
        }
        let at = Point::new(line, Column(col));
        let word = term.semantic_search_left(at)..=term.semantic_search_right(at);
        let selected = if self.extending
            && let Some(old) = self.current()
        {
            (*word.start()).min(*old.start())..=(*word.end()).max(*old.end())
        } else {
            word
        };
        self.extending = !self.extending;
        self.matches = vec![selected];
        self.index = 0;
    }

    /// Copy the current selection, or the displayed grid when nothing is selected.
    pub fn text(&self, viewer: &Viewer) -> String {
        let term = viewer.term();
        let first = Line(-(term.grid().display_offset() as i32));
        let (a, b) = self
            .current()
            .map(|m| (*m.start(), *m.end()))
            .unwrap_or_else(|| {
                (
                    Point::new(first, Column(0)),
                    Point::new(first + term.screen_lines() as i32 - 1, term.last_column()),
                )
            });
        term.bounds_to_string(a, b)
            .trim_end_matches('\n')
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::Example;

    #[test]
    fn find_navigates_wrapped_matches_and_reveals_history_in_both_directions() {
        let mut viewer = Example::Compact.open();
        viewer.output(b"\x1b[4;41HteST\r\nTEST");
        viewer.output(&b"\r\n"[..].repeat(30));
        let mut view = Inspection::default();
        view.find(&viewer, "test", true);
        assert_eq!(view.count(), "3/3");
        assert_eq!(view.text(&viewer), "TEST");
        view.step(false);
        assert_eq!(view.text(&viewer), "teST");
        assert!(view.current().unwrap().start().line.0 < 0);
        view.step(true);
        view.step(true);
        assert_eq!(view.count(), "1/3");
        view.find(&viewer, ".*", true);
        assert_eq!(view.count(), "0");
    }

    #[test]
    fn selecting_backwards_keeps_unicode_and_screen_geometry() {
        let mut viewer = Example::Compact.open();
        viewer.output("\x1b[4;1Hhello 你好 world".as_bytes());
        let mut view = Inspection::default();
        view.select(&viewer, 12, 3);
        assert_eq!(view.text(&viewer), "world");
        view.select(&viewer, 1, 3);
        assert_eq!(view.text(&viewer), "hello 你好 world");
        assert_eq!((viewer.columns(), viewer.rows()), (42, 24));
    }
}

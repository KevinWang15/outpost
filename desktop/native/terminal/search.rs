use super::Pane;
use alacritty_terminal::{
    grid::{Dimensions, Scroll},
    index::{Line, Point as CellPoint, Side},
    selection::{Selection, SelectionType},
    term::search::RegexSearch,
};
use gpui::*;
use std::ops::RangeInclusive;
pub use outpost_terminal_view::search::SearchOptions;
use outpost_terminal_view::search::{
    build_search_pattern, collect_search_matches, next_word_end, prev_word_start, pick_nearest_match_upward,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchStatus {
    pub total: usize,
    pub active: Option<usize>,
    pub truncated: bool,
    pub invalid_regex: bool,
}

#[derive(Default)]
pub(super) struct SearchState {
    pub(super) active: bool,
    pub(super) query: String,
    pub(super) options: SearchOptions,
    pub(super) matches: Vec<RangeInclusive<CellPoint>>,
    pub(super) current: Option<usize>,
    pub(super) truncated: bool,
    pub(super) invalid_regex: bool,
    pub(super) dirty: bool,
    pub(super) anchor: Option<CellPoint>,
}

impl Pane {
    pub fn search_status(&self) -> SearchStatus {
        SearchStatus {
            total: self.search.matches.len(),
            active: self.search.current,
            truncated: self.search.truncated,
            invalid_regex: self.search.invalid_regex,
        }
    }

    pub fn set_search(
        &mut self,
        query: &str,
        options: SearchOptions,
        reset_anchor: bool,
        cx: &mut Context<Self>,
    ) -> SearchStatus {
        self.search.active = true;
        self.search.query = query.to_owned();
        self.search.options = options;
        if reset_anchor || self.search.anchor.is_none() {
            self.search.anchor = Some(self.viewport_bottom_point());
        }
        if self.recompute_search(true) {
            self.note_scroll_activity(cx);
        }
        cx.notify();
        self.search_status()
    }

    pub fn clear_search(&mut self, cx: &mut Context<Self>) {
        if !self.search.active && self.search.matches.is_empty() && !self.search.invalid_regex {
            return;
        }
        self.search = SearchState::default();
        cx.notify();
    }

    pub fn refresh_search_if_dirty(&mut self) -> bool {
        if !self.search.active || !self.search.dirty {
            return false;
        }
        self.recompute_search(false);
        true
    }

    pub fn step_search(&mut self, next: bool, cx: &mut Context<Self>) -> bool {
        if !self.search.active {
            return false;
        }
        self.refresh_search_if_dirty();
        let len = self.search.matches.len();
        if len == 0 {
            return false;
        }
        let next_idx = match self.search.current {
            Some(i) if next => (i + 1) % len,
            Some(i) => {
                if i == 0 {
                    len - 1
                } else {
                    i - 1
                }
            }
            None if next => 0,
            None => len - 1,
        };
        self.search.current = Some(next_idx);
        let m = self.search.matches[next_idx].clone();
        self.search.anchor = Some(*m.start());
        if self.scroll_to_match(&m) {
            self.note_scroll_activity(cx);
        }
        cx.notify();
        true
    }

    /// iTerm2-style Tab / Shift+Tab: select the active match, or extend the selection
    /// by one word forward (`forward = true`) or backward (`forward = false`), copying it.
    pub fn extend_search_selection(
        &mut self,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.refresh_search_if_dirty();
        let idx = self.search.current?;
        let m = self.search.matches.get(idx)?.clone();
        let existing = self
            .term
            .selection
            .as_ref()
            .and_then(|s| s.to_range(&self.term))
            .filter(|r| r.start <= *m.start() && r.end >= *m.end());
        let (mut start, mut end) = match existing {
            Some(r) => (r.start, r.end),
            None => (*m.start(), *m.end()),
        };
        if existing.is_some() {
            if forward {
                end = next_word_end(&self.term, end);
            } else {
                start = prev_word_start(&self.term, start);
            }
        }
        let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
        sel.update(end, Side::Right);
        self.term.selection = Some(sel);
        let text = self.term.selection_to_string().filter(|s| !s.is_empty())?;
        self.pending_copy = None;
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        cx.notify();
        Some(text)
    }

    #[cfg(feature = "ui-tests")]
    pub fn active_match_text(&mut self) -> Option<String> {
        self.refresh_search_if_dirty();
        let idx = self.search.current?;
        let m = self.search.matches.get(idx)?;
        let mut sel = Selection::new(SelectionType::Simple, *m.start(), Side::Left);
        sel.update(*m.end(), Side::Right);
        let saved = self.term.selection.take();
        self.term.selection = Some(sel);
        let text = self.term.selection_to_string();
        self.term.selection = saved;
        text
    }

    #[cfg(feature = "ui-tests")]
    pub fn find(&mut self, query: &str, next: bool, cx: &mut Context<Self>) {
        if query.is_empty() {
            self.clear_search(cx);
            return;
        }
        if !self.search.active || self.search.query != query {
            self.set_search(query, self.search.options, true, cx);
        } else {
            self.step_search(next, cx);
        }
    }

    fn viewport_bottom_point(&self) -> CellPoint {
        let bottom_line = Line(
            self.term.screen_lines() as i32 - 1 - self.term.grid().display_offset() as i32,
        );
        CellPoint::new(
            bottom_line.max(self.term.topmost_line()),
            self.term.last_column(),
        )
    }

    fn recompute_search(&mut self, scroll_to_result: bool) -> bool {
        self.search.dirty = false;
        let prev_active_start = self
            .search
            .current
            .and_then(|i| self.search.matches.get(i))
            .map(|m| *m.start());
        let Some(pattern) = build_search_pattern(&self.search.query, self.search.options) else {
            self.search.matches.clear();
            self.search.current = None;
            self.search.truncated = false;
            self.search.invalid_regex = false;
            return false;
        };
        let Ok(mut regex) = RegexSearch::new(&pattern) else {
            self.search.matches.clear();
            self.search.current = None;
            self.search.truncated = false;
            self.search.invalid_regex = true;
            return false;
        };
        self.search.invalid_regex = false;
        let (matches, truncated) =
            collect_search_matches(&self.term, &mut regex, self.search.options.whole_word);
        self.search.matches = matches;
        self.search.truncated = truncated;
        if self.search.matches.is_empty() {
            self.search.current = None;
            return false;
        }
        let target = if scroll_to_result {
            let anchor = self
                .search
                .anchor
                .unwrap_or_else(|| self.viewport_bottom_point());
            pick_nearest_match_upward(&self.search.matches, anchor)
        } else if let Some(prev) = prev_active_start {
            pick_nearest_match_upward(&self.search.matches, prev)
        } else {
            self.search.matches.len() - 1
        };
        self.search.current = Some(target);
        if scroll_to_result {
            let m = self.search.matches[target].clone();
            return self.scroll_to_match(&m);
        }
        false
    }

    fn scroll_to_match(&mut self, m: &RangeInclusive<CellPoint>) -> bool {
        let screen_lines = self.term.screen_lines() as i32;
        if screen_lines <= 0 {
            return false;
        }
        let history = self.term.history_size() as i32;
        let offset = self.term.grid().display_offset() as i32;
        let line = m.start().line.0;
        let row = line + offset;
        let top_pad = 2.min(screen_lines / 3);
        let bot_pad = 1.min(screen_lines / 4);
        if row < top_pad || row >= screen_lines - bot_pad {
            let center = (screen_lines / 2).max(top_pad);
            let target_offset = (center - line).clamp(0, history);
            let delta = target_offset - offset;
            if delta != 0 {
                self.term.scroll_display(Scroll::Delta(delta));
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use outpost_terminal_view::search::{
        MAX_SEARCH_MATCHES, SearchOptions,
        build_search_pattern, collect_search_matches,
    };
    use outpost_terminal_view::{plan_draw_runs, SEARCH_ACTIVE_BG, SEARCH_ACTIVE_FG, SEARCH_MATCH_BG};
    use crate::terminal::{Events, SizeHint, tests::term_with};
    use alacritty_terminal::{
        grid::Dimensions,
        index::Line,
        term::{Config, Term, search::RegexSearch},
        vte::ansi::Processor,
    };

    #[test]
    fn search_collects_case_word_regex_wrapped_and_highlights_active_vs_other() {
        let term = term_with(
            b"Error error ERROR\r\nerr_code error-msg myerror\r\nwrapped_token_across_edge\r\n",
            20,
            6,
        );

        // Case-insensitive matches all case variations even when query contains uppercase.
        let pat = build_search_pattern("ERROR", SearchOptions::default()).unwrap();
        let mut rx = RegexSearch::new(&pat).unwrap();
        let (all, truncated) = collect_search_matches(&term, &mut rx, false);
        assert!(!truncated);
        assert_eq!(all.len(), 5);

        // Explicit case-sensitive with lowercase query excludes "Error" and "ERROR".
        let pat = build_search_pattern(
            "error",
            SearchOptions {
                case_sensitive: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut rx = RegexSearch::new(&pat).unwrap();
        let (cs, _) = collect_search_matches(&term, &mut rx, false);
        assert_eq!(cs.len(), 3);

        // Whole word matches standalone "error" and "error-msg" (hyphen is non-word), excludes "myerror".
        let (ww, _) = collect_search_matches(&term, &mut rx, true);
        assert_eq!(ww.len(), 2);

        // Wrapped line match spans across row boundary.
        let pat = build_search_pattern("wrapped_token_across_edge", SearchOptions::default()).unwrap();
        let mut rx = RegexSearch::new(&pat).unwrap();
        let (wrapped, _) = collect_search_matches(&term, &mut rx, true);
        assert_eq!(wrapped.len(), 1);
        assert_ne!(wrapped[0].start().line, wrapped[0].end().line);

        // Regex search with alternation and invalid regex rejection.
        let pat = build_search_pattern(
            "err_[a-z]+|ERROR",
            SearchOptions {
                case_sensitive: true,
                regex: true,
                whole_word: false,
            },
        )
        .unwrap();
        let mut rx = RegexSearch::new(&pat).unwrap();
        let (rx_matches, _) = collect_search_matches(&term, &mut rx, false);
        assert_eq!(rx_matches.len(), 2);
        let bad = build_search_pattern(
            "(unclosed",
            SearchOptions {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(RegexSearch::new(&bad).is_err());

        // Highlighting distinguishes active match (gold + dark ink) from other matches (amber).
        let (bgs, glyphs) = plan_draw_runs(
            term.renderable_content(),
            false,
            &all,
            all.get(1),
            term.screen_lines(),
        );
        assert!(bgs.iter().any(|bg| bg.color == SEARCH_ACTIVE_BG));
        assert!(bgs.iter().any(|bg| bg.color == SEARCH_MATCH_BG));
        assert!(glyphs.iter().any(|g| g.ink.fg == SEARCH_ACTIVE_FG));

        // Capping on large scrollback preserves the MAX_SEARCH_MATCHES most recent matches.
        let mut big = Term::new(
            Config {
                scrolling_history: 15_000,
                ..Default::default()
            },
            &SizeHint { cols: 10, rows: 4 },
            Events::default(),
        );
        let mut parser: Processor = Default::default();
        parser.advance(&mut big, &b"x\r\n".repeat(12_000));
        let pat = build_search_pattern("x", SearchOptions::default()).unwrap();
        let mut rx = RegexSearch::new(&pat).unwrap();
        let (capped, truncated) = collect_search_matches(&big, &mut rx, false);
        assert!(truncated);
        assert_eq!(capped.len(), MAX_SEARCH_MATCHES);
        // The newest match on the visible screen must be retained.
        assert!(capped.last().unwrap().start().line >= Line(0));
    }
}

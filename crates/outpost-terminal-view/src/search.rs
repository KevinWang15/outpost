//! Stateless terminal search and word movement for all native clients.
use alacritty_terminal::{
    grid::Dimensions,
    index::{Boundary, Column, Direction, Line, Point as CellPoint},
    term::{
        Term,
        cell::Flags,
        search::{RegexIter, RegexSearch},
    },
};
use std::ops::RangeInclusive;

pub const MAX_SEARCH_MATCHES: usize = 10_000;
const SEARCH_CHUNK_LINES: i32 = 4_096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_word: bool,
}

fn escape_regex_literal(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for c in query.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub fn build_search_pattern(query: &str, options: SearchOptions) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    let core = if options.regex {
        query.to_owned()
    } else {
        escape_regex_literal(query)
    };
    Some(if options.case_sensitive {
        format!("(?-i:{core})")
    } else {
        format!("(?i:{core})")
    })
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn primary_cell_char<T>(term: &Term<T>, point: CellPoint) -> char {
    let cell = &term.grid()[point];
    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) && point.column > Column(0) {
        term.grid()[CellPoint::new(point.line, point.column - 1)].c
    } else {
        cell.c
    }
}

fn matches_whole_word<T>(term: &Term<T>, m: &RangeInclusive<CellPoint>) -> bool {
    let start = *m.start();
    let end = *m.end();
    let last_col = term.last_column();
    let top_line = term.topmost_line();
    let bottom_line = Line(term.screen_lines() as i32 - 1);

    if is_word_char(primary_cell_char(term, start)) {
        let prev = if start.column > Column(0) {
            Some(CellPoint::new(start.line, start.column - 1))
        } else if start.line > top_line
            && term.grid()[start.line - 1i32][last_col]
                .flags
                .contains(Flags::WRAPLINE)
        {
            Some(CellPoint::new(start.line - 1i32, last_col))
        } else {
            None
        };
        if let Some(prev) = prev
            && is_word_char(primary_cell_char(term, prev))
        {
            return false;
        }
    }

    if is_word_char(primary_cell_char(term, end)) {
        let right_edge = term.expand_wide(end, Direction::Right);
        let next = if right_edge.column < last_col {
            Some(CellPoint::new(right_edge.line, right_edge.column + 1))
        } else if right_edge.line < bottom_line
            && term.grid()[right_edge.line][last_col]
                .flags
                .contains(Flags::WRAPLINE)
        {
            Some(CellPoint::new(right_edge.line + 1i32, Column(0)))
        } else {
            None
        };
        if let Some(mut next) = next {
            if term.grid()[next]
                .flags
                .contains(Flags::LEADING_WIDE_CHAR_SPACER)
                && next.line < bottom_line
            {
                next = CellPoint::new(next.line + 1i32, Column(0));
            }
            if is_word_char(primary_cell_char(term, next)) {
                return false;
            }
        }
    }

    true
}

pub fn collect_search_matches<T>(
    term: &Term<T>,
    regex: &mut RegexSearch,
    whole_word: bool,
) -> (Vec<RangeInclusive<CellPoint>>, bool) {
    let top_line = term.topmost_line();
    let bottom_line = Line(term.screen_lines() as i32 - 1);
    let last_col = term.last_column();
    if bottom_line < top_line {
        return (Vec::new(), false);
    }

    let mut chunk_end = CellPoint::new(bottom_line, last_col);
    let mut chunks: Vec<Vec<RangeInclusive<CellPoint>>> = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;

    loop {
        let raw_top = Line((chunk_end.line.0 - SEARCH_CHUNK_LINES + 1).max(top_line.0));
        let chunk_start = term.line_search_left(CellPoint::new(raw_top, Column(0)));
        let mut chunk_matches = Vec::new();
        let mut last_end: Option<CellPoint> = None;

        for m in RegexIter::new(chunk_start, chunk_end, Direction::Right, term, regex) {
            if *m.start() > *m.end() || last_end.is_some_and(|prev| *m.start() <= prev) {
                break;
            }
            last_end = Some(*m.end());
            if !whole_word || matches_whole_word(term, &m) {
                chunk_matches.push(m);
            }
        }

        if total + chunk_matches.len() > MAX_SEARCH_MATCHES {
            let keep = MAX_SEARCH_MATCHES.saturating_sub(total);
            let drop_prefix = chunk_matches.len().saturating_sub(keep);
            chunk_matches.drain(..drop_prefix);
            total += chunk_matches.len();
            if !chunk_matches.is_empty() {
                chunks.push(chunk_matches);
            }
            truncated = true;
            break;
        }

        total += chunk_matches.len();
        if !chunk_matches.is_empty() {
            chunks.push(chunk_matches);
        }

        if chunk_start.line <= top_line {
            break;
        }
        chunk_end = chunk_start.sub(term, Boundary::Grid, 1);
        if chunk_end >= chunk_start {
            break;
        }
    }

    let mut all = Vec::with_capacity(total);
    for mut chunk in chunks.into_iter().rev() {
        all.append(&mut chunk);
    }
    (all, truncated)
}

pub fn pick_nearest_match_upward(
    matches: &[RangeInclusive<CellPoint>],
    anchor: CellPoint,
) -> usize {
    let idx = matches.partition_point(|m| *m.start() <= anchor);
    if idx > 0 { idx - 1 } else { 0 }
}

pub fn next_word_end<T>(term: &Term<T>, current_end: CellPoint) -> CellPoint {
    let mut pt = term.expand_wide(current_end, Direction::Right);
    let bottom = CellPoint::new(Line(term.screen_lines() as i32 - 1), term.last_column());
    while pt < bottom {
        let next = pt.add(term, Boundary::Grid, 1);
        if next.line != pt.line
            && !term.grid()[pt.line][term.last_column()]
                .flags
                .contains(Flags::WRAPLINE)
        {
            break;
        }
        let c = primary_cell_char(term, next);
        if c.is_whitespace() {
            pt = next;
        } else {
            pt = next;
            // Extend through the contiguous non-whitespace token.
            let right = term.semantic_search_right(pt);
            if right >= pt {
                pt = right;
            }
            break;
        }
    }
    pt
}

pub fn prev_word_start<T>(term: &Term<T>, current_start: CellPoint) -> CellPoint {
    let mut pt = current_start;
    let top = CellPoint::new(term.topmost_line(), Column(0));
    while pt > top {
        let prev = pt.sub(term, Boundary::Grid, 1);
        if prev.line != pt.line
            && !term.grid()[prev.line][term.last_column()]
                .flags
                .contains(Flags::WRAPLINE)
        {
            break;
        }
        let c = primary_cell_char(term, prev);
        if c.is_whitespace() {
            pt = prev;
        } else {
            pt = prev;
            let left = term.semantic_search_left(pt);
            if left <= pt {
                pt = left;
            }
            break;
        }
    }
    pt
}

//! Stable unique `@handle` assignment (NFKD slug) and `@mention` parsing for Outpost Chat.

use std::collections::{HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

pub const EVERYONE_HANDLES: [&str; 3] = ["all", "channel", "here"];

pub fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in text.to_lowercase().nfkd() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    let capped: String = trimmed.chars().take(32).collect();
    capped.trim_end_matches('-').to_string()
}

pub struct HandleSubject<'a> {
    pub target_id: &'a str,
    pub session_id: &'a str,
    pub name: &'a str,
    pub target: &'a str,
}

/// Assign deterministic, unique handles across an owner's targets (`target_id/session_id -> handle`).
pub fn assign_handles(items: &[HandleSubject<'_>]) -> HashMap<String, String> {
    let mut result = HashMap::with_capacity(items.len());
    let mut used: HashSet<String> = EVERYONE_HANDLES.iter().map(|s| (*s).to_string()).collect();
    let mut base_counts: HashMap<String, usize> = HashMap::new();

    for item in items {
        let s = slug(item.name);
        let base = if s.is_empty() { "session".to_string() } else { s };
        *base_counts.entry(base).or_insert(0) += 1;
    }

    for item in items {
        let s = slug(item.name);
        let own = if s.is_empty() { "session".to_string() } else { s };
        let mut handle = if base_counts.get(&own).copied().unwrap_or(0) > 1 || used.contains(&own) {
            let t = slug(item.target);
            let t_slug = if t.is_empty() { "target".to_string() } else { t };
            let combined = format!("{own}-{t_slug}");
            combined.chars().take(48).collect()
        } else {
            own.clone()
        };
        let mut suffix = 2usize;
        while used.contains(&handle) {
            handle = format!("{own}-{suffix}");
            suffix += 1;
        }
        used.insert(handle.clone());
        result.insert(format!("{}/{}", item.target_id, item.session_id), handle);
    }
    result
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMentions {
    pub handles: Vec<String>,
    pub everyone: bool,
}

/// Extract `@handle` mentions in order, restricted to `known` handles plus `@all`/`@channel`/`@here`.
pub fn parse_mentions(text: &str, known: &[String]) -> ParsedMentions {
    let mut handles = Vec::new();
    let mut everyone = false;
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'@' {
            let preceded_by_boundary = if i == 0 {
                true
            } else {
                let prev = text[..i].chars().next_back().unwrap();
                !(prev.is_alphanumeric() || matches!(prev, '_' | '@' | '.' | '/' | '-'))
            };
            if preceded_by_boundary && i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphanumeric() {
                let start = i + 1;
                let mut end = start + 1;
                while end < bytes.len()
                    && end - start < 48
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-')
                {
                    end += 1;
                }
                let raw = text[start..end].to_ascii_lowercase();
                let candidate = raw.trim_end_matches('-');
                if EVERYONE_HANDLES.contains(&candidate) {
                    everyone = true;
                } else if known.iter().any(|k| k == candidate)
                    && !handles.iter().any(|h| h == candidate)
                {
                    handles.push(candidate.to_string());
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    ParsedMentions { handles, everyone }
}

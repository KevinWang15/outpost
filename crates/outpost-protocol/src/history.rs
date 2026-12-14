//! Cross-machine native conversation history indexing and search contracts.

use crate::harness::HarnessId;
use crate::validate::is_hex_lower;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HistoryMode {
    Keyword,
    Substring,
    Semantic,
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HistoryRole {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HistoryGroupBy {
    Session,
    Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HistorySort {
    Relevance,
    Newest,
    Oldest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryMachine {
    pub id: String,
    pub name: String,
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySource {
    pub id: String,
    pub tool: HarnessId,
    pub native_id: String,
    pub home: String,
    pub path: String,
    pub title: String,
    pub cwd: String,
    pub size: u64,
    pub modified: String,
    pub forked_from: Option<String>,
    pub managed_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryCheckpoint {
    pub offset: u64,
    pub size: u64,
    pub source_size: u64,
    pub modified: String,
    pub generation: String,
    pub prefix: String,
    pub prefix_size: u64,
    pub tail: String,
    pub tail_size: u64,
    pub identity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryMessage {
    pub position: u64,
    pub identity: String,
    pub role: HistoryRole,
    pub kind: String,
    pub text: String,
    pub timestamp: Option<String>,
    pub turn_id: Option<String>,
    pub truncated: bool,
    pub total_chars: u64,
    pub content_hash: String,
}

impl HistoryMessage {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !is_hex_lower(&self.content_hash, 64) {
            return Err("Invalid history message contentHash.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryCatalog {
    pub sources: Vec<HistorySource>,
    pub next: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryBatchFile {
    pub source: HistorySource,
    pub checkpoint: HistoryCheckpoint,
    pub reset: bool,
    pub messages: Vec<HistoryMessage>,
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryBatch {
    pub files: Vec<HistoryBatchFile>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySearchInput {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<HistoryMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<HistoryRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<HistoryGroupBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<HistorySort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_similarity: Option<f64>,
}

// The web reader consumes this subset of the richer MCP pages. Paired
// workspaces serialize only these fields, including inside nested objects.
#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct HistoryMachineLabel {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HistoryMatchType {
    Text,
    Semantic,
    Both,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct HistoryExcerpt {
    pub cursor: String,
    pub role: HistoryRole,
    pub timestamp: Option<String>,
    pub text: String,
    pub source_truncated: bool,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HistorySearchHit {
    #[serde(flatten)]
    pub excerpt: HistoryExcerpt,
    pub machine: HistoryMachineLabel,
    pub tool: HarnessId,
    pub title: String,
    pub cwd: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub outpost_session_id: Option<String>,
    pub native_session_id: String,
    pub snippet_offset: usize,
    pub matching_messages: usize,
    pub match_type: HistoryMatchType,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub similarity: Option<f64>,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HistorySearchPage {
    pub results: Vec<HistorySearchHit>,
    pub next_offset: Option<usize>,
    pub semantic_status: String,
    pub partial: bool,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HistoryContextMessage {
    #[serde(flatten)]
    pub excerpt: HistoryExcerpt,
    pub truncated: bool,
    pub total_chars: usize,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HistoryContextPage {
    pub messages: Vec<HistoryContextMessage>,
    pub before_cursor: Option<String>,
    pub after_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HistoryMessagePage {
    pub text: String,
    pub total_chars: usize,
    pub next_offset: Option<usize>,
}

/// Slice a large history message by Unicode scalar (code point) offsets.
pub fn history_message_page(text: &str, offset: usize, limit: usize) -> HistoryMessagePage {
    let mut start = text.len();
    let mut end = text.len();
    let mut total_chars = 0usize;
    for (byte_idx, _) in text.char_indices() {
        if total_chars == offset {
            start = byte_idx;
        }
        if total_chars == offset.saturating_add(limit) {
            end = byte_idx;
        }
        total_chars += 1;
    }
    if offset >= total_chars {
        start = text.len();
        end = text.len();
    }
    let next_offset = if offset.saturating_add(limit) < total_chars {
        Some(offset + limit)
    } else {
        None
    };
    HistoryMessagePage { text: text[start..end].to_string(), total_chars, next_offset }
}

/// Embedded JSON tool schema definitions for the 5 history MCP tools.
pub const HISTORY_TOOLS_JSON: &str = include_str!("../../../shared-data/historyTools.json");

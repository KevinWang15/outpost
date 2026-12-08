//! Native coding-tool turn activity state shared across sessions, terminals, chat, and Desktop tabs.

use crate::validate::is_hex_lower;
use serde::{Deserialize, Serialize};

/// What a `waiting` session needs from the user (OSC 7501 `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

impl BlockedKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Permission => "Needs approval",
            Self::Question => "Waiting for answer",
            Self::Auth => "Needs sign-in",
        }
    }
}

/// Turn-level execution state reported by a terminal driver or chat host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ActivityState {
    Working,
    Waiting,
    Idle,
    Finished,
    Error,
    Unknown,
}

impl ActivityState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Working => "Working",
            Self::Waiting => "Waiting for you",
            Self::Idle => "Idle",
            Self::Finished => "Needs you",
            Self::Error => "Error",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ActivityObservation {
    Current,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionActivity {
    pub state: ActivityState,
    pub blocked_kind: Option<BlockedKind>,
    pub progress: Option<u8>,
    pub updated_at: Option<String>,
    pub completion_id: Option<String>,
    pub detail: Option<String>,
    pub observation: ActivityObservation,
    pub observed_at: Option<String>,
}

impl SessionActivity {
    pub fn unavailable(detail: impl Into<String>) -> Self {
        let mut detail = detail.into();
        truncate_chars(&mut detail, 4096);
        Self {
            state: ActivityState::Unknown,
            blocked_kind: None,
            progress: None,
            updated_at: None,
            completion_id: None,
            detail: Some(detail),
            observation: ActivityObservation::Unavailable,
            observed_at: None,
        }
    }

    pub fn idle(observed_at: Option<String>) -> Self {
        Self {
            state: ActivityState::Idle,
            blocked_kind: None,
            progress: None,
            updated_at: None,
            completion_id: None,
            detail: None,
            observation: ActivityObservation::Current,
            observed_at,
        }
    }

    pub fn label(&self) -> String {
        if self.state == ActivityState::Waiting
            && let Some(kind) = self.blocked_kind
        {
            return kind.label().to_string();
        }
        if self.state == ActivityState::Working
            && let Some(pct) = self.progress
        {
            return format!("Working · {pct}%");
        }
        self.state.label().to_string()
    }

    /// Enforce wire & IPC invariants and bound `detail` to 4096 characters.
    pub fn validated(mut self) -> Result<Self, &'static str> {
        if self.blocked_kind.is_some() && self.state != ActivityState::Waiting {
            return Err("blockedKind is only valid while waiting.");
        }
        if let Some(p) = self.progress
            && (!matches!(self.state, ActivityState::Working | ActivityState::Waiting) || p > 100)
        {
            return Err("progress must be 0..=100 while working or waiting.");
        }
        if self.observed_at.as_ref().is_some_and(|s| s.len() > 64)
            || self.updated_at.as_ref().is_some_and(|s| s.len() > 64)
        {
            return Err("activity timestamps exceed 64 characters.");
        }
        if let Some(ref cid) = self.completion_id
            && !is_hex_lower(cid, 64)
        {
            return Err("completionId must be 64 lowercase hex characters.");
        }
        if (self.state == ActivityState::Finished) != self.completion_id.is_some() {
            return Err("completionId must be present iff state is finished.");
        }
        if self.observation == ActivityObservation::Unavailable
            && (self.state != ActivityState::Unknown || self.observed_at.is_some())
        {
            return Err("unavailable activity must have state=unknown and observedAt=null.");
        }
        if let Some(ref mut d) = self.detail {
            truncate_chars(d, 4096);
        }
        Ok(self)
    }
}

fn truncate_chars(s: &mut String, max_chars: usize) {
    if let Some((idx, _)) = s.char_indices().nth(max_chars) {
        s.truncate(idx);
    }
}

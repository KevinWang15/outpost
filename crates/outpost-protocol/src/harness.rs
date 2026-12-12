//! Coding harness registry loaded from `shared-data/harnesses.json`, plus command preview & fork naming.

use crate::provider::ProviderApi;
use crate::validate::shell_quote;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HarnessId {
    Claude,
    Codex,
    Kimi,
    Deepseek,
    Antigravity,
    Pi,
    Omp,
    Opencode,
    Nex,
}

impl HarnessId {
    pub const ALL: [Self; 9] = [
        Self::Claude,
        Self::Codex,
        Self::Kimi,
        Self::Deepseek,
        Self::Antigravity,
        Self::Pi,
        Self::Omp,
        Self::Opencode,
        Self::Nex,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Kimi => "kimi",
            Self::Deepseek => "deepseek",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
            Self::Omp => "omp",
            Self::Opencode => "opencode",
            Self::Nex => "nex",
        }
    }

    pub fn from_str_id(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "kimi" => Some(Self::Kimi),
            "deepseek" => Some(Self::Deepseek),
            "antigravity" => Some(Self::Antigravity),
            "pi" => Some(Self::Pi),
            "omp" => Some(Self::Omp),
            "opencode" => Some(Self::Opencode),
            "nex" => Some(Self::Nex),
            _ => None,
        }
    }

    pub fn definition(self) -> &'static HarnessDef {
        harnesses().iter().find(|h| h.id == self).expect("all HarnessId variants exist in harnesses.json")
    }

    pub fn label(self) -> &'static str {
        &self.definition().label
    }

    pub fn supports_terminal(self) -> bool {
        self.definition().terminal
    }

    pub fn image_paste(self) -> HarnessImagePaste {
        self.definition().image_paste
    }

    pub fn storage_key(self) -> &'static str {
        &self.definition().storage_key
    }

    pub fn valid_native_id(self, value: &str) -> bool {
        native_id_regexes()[self as usize].is_match(value)
    }

    pub fn native_id_hint(self) -> &'static str {
        &self.definition().native_id_hint
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HarnessImagePaste {
    Clipboard,
    Path,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum DriverKind {
    Terminal,
    Chat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum HarnessInstaller {
    Script { url: String, shell: String },
    Npm { package: String, node: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessDef {
    pub id: HarnessId,
    pub label: String,
    pub command: String,
    pub installer: Option<HarnessInstaller>,
    pub native_id: String,
    pub native_id_hint: String,
    pub selection_options: Vec<String>,
    pub storage_key: String,
    pub storage_directory: String,
    pub instructions: Vec<DriverKind>,
    pub servers: Vec<DriverKind>,
    pub terminal: bool,
    pub image_paste: HarnessImagePaste,
    pub chat_adapter: Option<String>,
    #[serde(default)]
    pub acp_args: Option<Vec<String>>,
    pub provider_apis: Vec<ProviderApi>,
}

pub fn harnesses() -> &'static [HarnessDef] {
    static DEFS: OnceLock<Vec<HarnessDef>> = OnceLock::new();
    DEFS.get_or_init(|| {
        let defs: Vec<HarnessDef> = serde_json::from_str(include_str!("../../../shared-data/harnesses.json"))
            .expect("shared-data/harnesses.json must be valid JSON");
        assert_eq!(defs.len(), HarnessId::ALL.len());
        defs
    })
}

fn native_id_regexes() -> &'static [Regex] {
    static REGEXES: OnceLock<Vec<Regex>> = OnceLock::new();
    REGEXES.get_or_init(|| {
        HarnessId::ALL
            .iter()
            .map(|id| Regex::new(&id.definition().native_id).expect("valid harness nativeId regex"))
            .collect()
    })
}

fn shell_tokens(args: &str) -> Vec<String> {
    static TOK: OnceLock<Regex> = OnceLock::new();
    let re = TOK.get_or_init(|| Regex::new(r#"(?:[^\s'"]+|'[^']*'|"[^"]*")+"#).unwrap());
    re.find_iter(args).map(|m| m.as_str().to_string()).collect()
}

/// Whether raw user arguments already supply a session/resume selection flag for `tool`.
pub fn args_select_session(tool: HarnessId, args: &str) -> bool {
    let options = &tool.definition().selection_options;
    for token in shell_tokens(args) {
        if token == "--" {
            break;
        }
        if options.iter().any(|opt| {
            token == *opt
                || token.starts_with(&format!("{opt}="))
                || (opt.starts_with('-') && opt.len() == 2 && token.starts_with(opt.as_str()))
        }) {
            return true;
        }
    }
    false
}

fn format_preview_arg(arg: &str) -> String {
    let simple = !arg.is_empty()
        && (arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b':' | b'@' | b'=' | b'+' | b'-')
        }) || (arg.starts_with('<')
            && arg.ends_with('>')
            && arg[1..arg.len() - 1]
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-')));
    if simple { arg.to_string() } else { shell_quote(arg) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct StartCommandPreview {
    pub command: String,
    pub note: String,
}

/// Translate cross-harness reasoning effort synonyms (`none` <-> `off`) to each harness's native spelling.
pub fn map_reasoning_effort_for_harness(tool: HarnessId, effort: &str) -> &str {
    match tool {
        HarnessId::Codex | HarnessId::Antigravity | HarnessId::Nex
            if effort.eq_ignore_ascii_case("off") =>
        {
            "none"
        }
        HarnessId::Kimi | HarnessId::Deepseek | HarnessId::Pi | HarnessId::Omp
            if effort.eq_ignore_ascii_case("none") =>
        {
            "off"
        }
        _ => effort,
    }
}

/// Human-readable preview of the command Outpost runs when a session starts.
pub fn preview_start_command(
    tool: HarnessId,
    instructions: Option<&str>,
    model: Option<&str>,
    context_window: Option<u64>,
    reasoning_effort: Option<&str>,
    args: &str,
    conversation: Option<&str>,
) -> StartCommandPreview {
    let def = tool.definition();
    let extra = args.trim();
    if !def.terminal {
        let acp_args: Vec<&str> = def
            .acp_args
            .as_ref()
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_else(|| vec!["acp"]);
        let mut parts = vec![def.command.as_str()];
        parts.extend(acp_args);
        let command = parts.join(" ");
        let note = match conversation {
            Some(c) => format!("Runs over ACP and loads conversation {c}."),
            None => "Runs over ACP and starts a new conversation automatically on next start.".to_string(),
        };
        return StartCommandPreview { command, note };
    }

    let mut parts = vec![def.command.clone()];
    if let Some(instr) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
        match tool {
            HarnessId::Claude | HarnessId::Pi | HarnessId::Omp => {
                parts.push("--append-system-prompt".into());
                parts.push(instr.into());
            }
            HarnessId::Codex => {
                parts.push("-c".into());
                parts.push(format!(
                    "developer_instructions={}",
                    serde_json::to_string(instr).unwrap_or_default()
                ));
            }
            _ => {}
        }
    }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        match tool {
            HarnessId::Claude | HarnessId::Kimi | HarnessId::Antigravity | HarnessId::Pi | HarnessId::Omp | HarnessId::Opencode => {
                parts.push("--model".into());
                parts.push(m.into());
            }
            HarnessId::Codex => {
                parts.push("-c".into());
                parts.push(format!("model={}", serde_json::to_string(m).unwrap_or_default()));
            }
            _ => {}
        }
    }
    if let Some(tokens) = context_window
        && tool == HarnessId::Codex
    {
        parts.push("-c".into());
        parts.push(format!("model_context_window={tokens}"));
    }
    if let Some(effort) = reasoning_effort.map(str::trim).filter(|s| !s.is_empty()) {
        let mapped = map_reasoning_effort_for_harness(tool, effort);
        match tool {
            HarnessId::Claude | HarnessId::Antigravity => {
                parts.push("--effort".into());
                parts.push(mapped.into());
            }
            HarnessId::Codex => {
                parts.push("-c".into());
                parts.push(format!(
                    "model_reasoning_effort={}",
                    serde_json::to_string(mapped).unwrap_or_default()
                ));
            }
            HarnessId::Pi | HarnessId::Omp => {
                parts.push("--thinking".into());
                parts.push(mapped.into());
            }
            _ => {}
        }
    }

    let custom_selection = conversation.is_none() && args_select_session(tool, extra);
    let allocates_fresh = matches!(tool, HarnessId::Claude | HarnessId::Kimi | HarnessId::Pi);
    if let Some(conv) = conversation {
        match tool {
            HarnessId::Claude | HarnessId::Omp => {
                parts.push("--resume".into());
                parts.push(conv.into());
            }
            HarnessId::Codex => {
                parts.push("resume".into());
                parts.push(conv.into());
            }
            HarnessId::Kimi | HarnessId::Opencode => {
                parts.push("--session".into());
                parts.push(conv.into());
            }
            HarnessId::Antigravity => {
                parts.push("--conversation".into());
                parts.push(conv.into());
            }
            HarnessId::Pi => {
                parts.push("--session-id".into());
                parts.push(conv.into());
            }
            HarnessId::Nex => {
                parts.push("-r".into());
                parts.push(conv.into());
            }
            HarnessId::Deepseek => {}
        }
    } else if !custom_selection && allocates_fresh {
        match tool {
            HarnessId::Claude | HarnessId::Pi => {
                parts.push("--session-id".into());
                parts.push("<new-id>".into());
            }
            HarnessId::Kimi => {
                parts.push("--session".into());
                parts.push("<new-id>".into());
            }
            _ => {}
        }
    }

    let base = parts.iter().map(|p| format_preview_arg(p)).collect::<Vec<_>>().join(" ");
    let command = if extra.is_empty() { base } else { format!("{base} {extra}") };
    let attached = "Outpost adds its MCP server and hooks where the tool supports them.";
    let note = if conversation.is_some() {
        format!("Resumes this conversation on start and remembers new IDs when you /new or /resume inside the tool. {attached}")
    } else if custom_selection {
        "Uses your session arguments directly without adding an Outpost resume flag; Outpost remembers the active conversation once started.".to_string()
    } else if allocates_fresh {
        format!("Allocates a fresh conversation ID on next start and remembers it for future restarts. {attached}")
    } else {
        format!("Starts a new conversation on next start and remembers the ID the tool gives it. {attached}")
    };
    StartCommandPreview { command, note }
}

/// Suggest a unique fork session name based on the source session and existing names on the machine.
pub fn fork_name(source: &str, existing: &[String]) -> String {
    let taken: HashSet<String> = existing.iter().map(|s| s.to_ascii_lowercase()).collect();
    let base = source.trim();
    for n in 2usize.. {
        let suffix = format!(" ({n})");
        let max_prefix = 80usize.saturating_sub(suffix.chars().count());
        let prefix: String = base.chars().take(max_prefix).collect();
        let candidate = format!("{}{suffix}", prefix.trim_end());
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

/// Default Git worktree directory beside `root_dir`, named after `branch`.
pub fn worktree_path(root_dir: &str, branch: &str) -> String {
    let sep = if root_dir.contains('\\') && !root_dir.contains('/') { '\\' } else { '/' };
    let trimmed = root_dir.trim_end_matches(['/', '\\']);
    let slug: String = branch
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let leaf = if slug.is_empty() { "worktree".to_string() } else { slug };
    if let Some((parent, base)) = trimmed.rsplit_once(sep) {
        if parent.is_empty() {
            format!("{sep}{base}-{leaf}")
        } else {
            format!("{parent}{sep}{base}-{leaf}")
        }
    } else {
        format!("{trimmed}-{leaf}")
    }
}

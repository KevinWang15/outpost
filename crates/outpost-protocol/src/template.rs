//! Reusable session templates with optional Liquid-style (`{{ var | filter: arg }}`)
//! variable interpolation and full `change-case` filter support.
//!
//! Kept in lockstep with `shared/sessionTemplate.ts` so Web, Server, and Native Desktop
//! extract the exact same variable metadata and render identical output.

use crate::error::{ErrorField, ValidationError};
use crate::harness::HarnessId;
use crate::provider::is_provider_id;
use crate::proxy::is_proxy_id;
use crate::session::MAX_ENV_VARS;
use crate::validate::has_control_chars;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const MAX_TEMPLATES: usize = 100;
pub const MAX_TEMPLATE_NAME_LEN: usize = 80;
pub const MAX_TEMPLATE_DESCRIPTION_LEN: usize = 280;
pub const MAX_TEMPLATE_SESSION_NAME_LEN: usize = 512;
pub const MAX_TEMPLATE_ROOT_DIR_LEN: usize = 4096;
pub const MAX_TEMPLATE_INSTRUCTIONS_LEN: usize = 32_000;
pub const MAX_TEMPLATE_CHOICE_LEN: usize = 512;
pub const MAX_TEMPLATE_CONTEXT_WINDOW_LEN: usize = 256;
pub const MAX_TEMPLATE_REASONING_EFFORT_LEN: usize = 256;
pub const MAX_TEMPLATE_MCP_SERVERS_LEN: usize = 64_000;
pub const MAX_TEMPLATE_ARGS_LEN: usize = 8192;
pub const MAX_TEMPLATE_ENV_NAME_LEN: usize = 256;
pub const MAX_TEMPLATE_ENV_VALUE_LEN: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTemplateEnvVar {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
}

/// Raw session form values saved inside a template. Any text field may optionally contain
/// Liquid expressions such as `{{ name | upcase | truncate: 10 }}` or `{{ project | kebabCase }}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTemplateFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default)]
    pub session_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<HarnessId>,
    #[serde(default)]
    pub root_dir: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub context_window: String,
    #[serde(default)]
    pub reasoning_effort: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub mcp_servers: String,
    #[serde(default)]
    pub args: String,
    #[serde(default)]
    pub env: Vec<SessionTemplateEnvVar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// Request payload to create or update a session template.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTemplateInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub fields: SessionTemplateFields,
}

/// Stored and returned session template, including auto-resolved variable metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTemplate {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub fields: SessionTemplateFields,
    /// Auto-resolved unique Liquid variable names across `fields`, in first-appearance order.
    #[serde(default)]
    pub variables: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl SessionTemplateInput {
    /// Normalize and validate template input, returning a cleaned copy ready to persist.
    pub fn normalized(&self) -> Result<Self, ValidationError> {
        let name = self.name.trim().to_owned();
        if name.is_empty()
            || name.chars().count() > MAX_TEMPLATE_NAME_LEN
            || has_control_chars(&name)
        {
            return Err(ValidationError::field(
                ErrorField::Name,
                format!(
                    "Template name must be 1 to {MAX_TEMPLATE_NAME_LEN} characters without control characters."
                ),
            ));
        }

        let description = self.description.trim().to_owned();
        if description.chars().count() > MAX_TEMPLATE_DESCRIPTION_LEN
            || has_control_chars(&description)
        {
            return Err(ValidationError::field(
                ErrorField::Description,
                format!(
                    "Description must be at most {MAX_TEMPLATE_DESCRIPTION_LEN} characters without control characters."
                ),
            ));
        }

        let mut fields = self.fields.clone();
        fields.target_id = fields
            .target_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(ref tid) = fields.target_id
            && (tid.len() > 128 || has_control_chars(tid))
        {
            return Err(ValidationError::new("Invalid machine ID."));
        }

        fields.session_name = fields.session_name.trim().to_owned();
        if fields.session_name.chars().count() > MAX_TEMPLATE_SESSION_NAME_LEN
            || has_control_chars(&fields.session_name)
        {
            return Err(ValidationError::field(
                ErrorField::SessionName,
                format!(
                    "Session name must be at most {MAX_TEMPLATE_SESSION_NAME_LEN} characters without control characters."
                ),
            ));
        }

        fields.root_dir = fields.root_dir.trim().to_owned();
        if fields.root_dir.chars().count() > MAX_TEMPLATE_ROOT_DIR_LEN
            || has_control_chars(&fields.root_dir)
        {
            return Err(ValidationError::field(
                ErrorField::RootDir,
                "Project directory is too long or contains control characters.",
            ));
        }

        if fields.instructions.chars().count() > MAX_TEMPLATE_INSTRUCTIONS_LEN
            || fields.instructions.contains('\0')
        {
            return Err(ValidationError::field(
                ErrorField::Instructions,
                format!(
                    "Instructions must be at most {MAX_TEMPLATE_INSTRUCTIONS_LEN} characters."
                ),
            ));
        }

        fields.model = fields.model.trim().to_owned();
        if fields.model.chars().count() > MAX_TEMPLATE_CHOICE_LEN
            || has_control_chars(&fields.model)
        {
            return Err(ValidationError::field(
                ErrorField::Model,
                "Model is too long or contains control characters.",
            ));
        }

        fields.context_window = fields.context_window.trim().to_owned();
        if fields.context_window.chars().count() > MAX_TEMPLATE_CONTEXT_WINDOW_LEN
            || has_control_chars(&fields.context_window)
        {
            return Err(ValidationError::field(
                ErrorField::ContextWindow,
                "Max context window is too long or contains control characters.",
            ));
        }

        fields.reasoning_effort = fields.reasoning_effort.trim().to_owned();
        if fields.reasoning_effort.chars().count() > MAX_TEMPLATE_REASONING_EFFORT_LEN
            || has_control_chars(&fields.reasoning_effort)
        {
            return Err(ValidationError::field(
                ErrorField::ReasoningEffort,
                "Reasoning effort is too long or contains control characters.",
            ));
        }

        fields.mode = fields.mode.trim().to_owned();
        if fields.mode.chars().count() > MAX_TEMPLATE_CHOICE_LEN || has_control_chars(&fields.mode)
        {
            return Err(ValidationError::field(
                ErrorField::Mode,
                "Mode is too long or contains control characters.",
            ));
        }

        if fields.mcp_servers.chars().count() > MAX_TEMPLATE_MCP_SERVERS_LEN
            || fields.mcp_servers.contains('\0')
        {
            return Err(ValidationError::field(
                ErrorField::McpServers,
                "MCP servers JSON is too large.",
            ));
        }
        if !fields.mcp_servers.trim().is_empty() && !fields.mcp_servers.contains("{{") {
            let parsed: serde_json::Value =
                serde_json::from_str(&fields.mcp_servers).map_err(|err| {
                    ValidationError::field(
                        ErrorField::McpServers,
                        format!("MCP servers are not valid JSON: {err}"),
                    )
                })?;
            if !parsed.is_object() {
                return Err(ValidationError::field(
                    ErrorField::McpServers,
                    "MCP servers must be a JSON object.",
                ));
            }
        }

        if fields.args.chars().count() > MAX_TEMPLATE_ARGS_LEN || fields.args.contains('\0') {
            return Err(ValidationError::field(
                ErrorField::Args,
                format!("Arguments must be at most {MAX_TEMPLATE_ARGS_LEN} characters."),
            ));
        }

        // Drop completely empty env rows, validate remaining rows.
        fields
            .env
            .retain(|row| !row.name.trim().is_empty() || !row.value.is_empty());
        if fields.env.len() > MAX_ENV_VARS {
            return Err(ValidationError::field(
                ErrorField::Env,
                format!("At most {MAX_ENV_VARS} environment variables are allowed."),
            ));
        }
        let mut seen_env = HashSet::with_capacity(fields.env.len());
        for row in &mut fields.env {
            row.name = row.name.trim().to_owned();
            if row.name.is_empty()
                || row.name.chars().count() > MAX_TEMPLATE_ENV_NAME_LEN
                || has_control_chars(&row.name)
            {
                return Err(ValidationError::field(
                    ErrorField::Env,
                    "Each environment variable needs a valid name.",
                ));
            }
            if row.value.chars().count() > MAX_TEMPLATE_ENV_VALUE_LEN || row.value.contains('\0') {
                return Err(ValidationError::field(
                    ErrorField::Env,
                    "Environment variable value is too long or contains NUL bytes.",
                ));
            }
            if !row.name.contains("{{") && !seen_env.insert(row.name.clone()) {
                return Err(ValidationError::field(
                    ErrorField::Env,
                    "Environment variable names must be unique.",
                ));
            }
        }

        fields.proxy = fields
            .proxy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(ref proxy) = fields.proxy
            && !is_proxy_id(proxy)
        {
            return Err(ValidationError::field(ErrorField::Proxy, "Invalid proxy ID."));
        }

        fields.provider = fields
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(ref provider) = fields.provider
            && !is_provider_id(provider)
        {
            return Err(ValidationError::field(
                ErrorField::Provider,
                "Invalid provider ID.",
            ));
        }

        Ok(Self {
            name,
            description,
            fields,
        })
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        self.normalized().map(|_| ())
    }
}

// ============================================================================
// Liquid-style Template Parser & Evaluator + change-case Filters
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Literal(String),
    Expr {
        raw: String,
        trim_left: bool,
        trim_right: bool,
        parsed: ParsedExpr,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BaseExpr {
    Variable(String),
    Literal(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FilterCall {
    name: String,
    args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedExpr {
    base: BaseExpr,
    filters: Vec<FilterCall>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EvalValue {
    Str(String),
    List(Vec<String>),
}

impl EvalValue {
    fn into_string(self) -> String {
        match self {
            Self::Str(s) => s,
            Self::List(items) => items.concat(),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Str(s) => s.is_empty(),
            Self::List(items) => items.is_empty(),
        }
    }
}

fn is_valid_var_name(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    if matches!(s, "true" | "false" | "nil" | "null" | "empty" | "blank") {
        return false;
    }
    let bytes = s.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return false;
    }
    if bytes.last() == Some(&b'.') || s.contains("..") {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_number_literal(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    let mut saw_dot = false;
    let mut saw_digit = false;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot && saw_digit {
            saw_dot = true;
            saw_digit = false;
        } else {
            return false;
        }
    }
    saw_digit
}

fn unquote_string(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let quote = bytes[0];
    if (quote != b'\'' && quote != b'"') || bytes[bytes.len() - 1] != quote {
        return None;
    }
    let inner = &s[1..s.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                match next {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '\'' => out.push('\''),
                    '"' => out.push('"'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                // Dangling escape means malformed string literal
                return None;
            }
        } else if c as u32 == quote as u32 {
            // Unescaped quote inside literal means it's not one single quoted string
            return None;
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn split_unquoted(input: &str, delim: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in input.chars() {
        if let Some(q) = quote {
            current.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            current.push(c);
        } else if c == delim {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    parts.push(current);
    parts
}

fn split_once_unquoted(input: &str, delim: char) -> Option<(&str, &str)> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, c) in input.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
        } else if c == delim {
            return Some((&input[..idx], &input[idx + c.len_utf8()..]));
        }
    }
    None
}

fn parse_expression(body: &str) -> Option<ParsedExpr> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    let segments = split_unquoted(trimmed, '|');
    let head = segments[0].trim();
    let base = if let Some(s) = unquote_string(head) {
        BaseExpr::Literal(s)
    } else if matches!(head, "nil" | "null" | "empty" | "blank") {
        BaseExpr::Literal(String::new())
    } else if head == "true" || head == "false" || is_number_literal(head) {
        BaseExpr::Literal(head.to_owned())
    } else if is_valid_var_name(head) {
        BaseExpr::Variable(head.to_owned())
    } else {
        return None;
    };

    let mut filters = Vec::new();
    for seg in &segments[1..] {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let (name_raw, args_raw) = match split_once_unquoted(seg, ':') {
            Some((n, a)) => (n.trim(), Some(a)),
            None => (seg, None),
        };
        if name_raw.is_empty() {
            continue;
        }
        let args = match args_raw {
            None => Vec::new(),
            Some(raw) => split_unquoted(raw, ',')
                .into_iter()
                .map(|part| {
                    let p = part.trim();
                    unquote_string(p).unwrap_or_else(|| p.to_owned())
                })
                .collect(),
        };
        filters.push(FilterCall {
            name: name_raw.to_owned(),
            args,
        });
    }

    Some(ParsedExpr { base, filters })
}

/// Find the byte offset of the closing `}}` (or `-}}`) starting at `start`, ignoring quotes.
fn find_close_mustache(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
        } else if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
        } else if b == b'}' && i + 1 < bytes.len() && bytes[i + 1] == b'}' {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

fn find_raw_tag_end(input: &str, start: usize) -> Option<(usize, bool)> {
    // Expects input[start..] to start with "{%"
    let rest = &input[start + 2..];
    let close = rest.find("%}")?;
    let inner = rest[..close].trim();
    let inner = inner.strip_prefix('-').unwrap_or(inner);
    let inner = inner.strip_suffix('-').unwrap_or(inner).trim();
    if inner == "raw" {
        Some((start + 2 + close + 2, true))
    } else if inner == "endraw" {
        Some((start + 2 + close + 2, false))
    } else {
        None
    }
}

fn tokenize(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut lit = String::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Support Liquid {% raw %}...{% endraw %}
        if bytes[i] == b'{' && i + 1 < bytes.len() && bytes[i + 1] == b'%' {
            if let Some((after_open, true)) = find_raw_tag_end(input, i) {
                // Find matching {% endraw %}
                let mut search = after_open;
                let mut found = None;
                while let Some(rel) = input[search..].find("{%") {
                    let pos = search + rel;
                    if let Some((after_close, false)) = find_raw_tag_end(input, pos) {
                        found = Some((pos, after_close));
                        break;
                    }
                    search = pos + 2;
                }
                if let Some((endraw_start, after_endraw)) = found {
                    lit.push_str(&input[after_open..endraw_start]);
                    i = after_endraw;
                    continue;
                }
            }
        }

        if bytes[i] == b'{' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(close) = find_close_mustache(input, i + 2) {
                let raw_tag = &input[i..close + 2];
                let mut inner = &input[i + 2..close];
                let trim_left = if let Some(rest) = inner.strip_prefix('-') {
                    inner = rest;
                    true
                } else {
                    false
                };
                let trim_right = if let Some(rest) = inner.strip_suffix('-') {
                    inner = rest;
                    true
                } else {
                    false
                };

                if let Some(parsed) = parse_expression(inner) {
                    if !lit.is_empty() {
                        tokens.push(Token::Literal(std::mem::take(&mut lit)));
                    }
                    tokens.push(Token::Expr {
                        raw: raw_tag.to_owned(),
                        trim_left,
                        trim_right,
                        parsed,
                    });
                    i = close + 2;
                    continue;
                } else {
                    lit.push_str(raw_tag);
                    i = close + 2;
                    continue;
                }
            }
        }

        // Advance one UTF-8 char
        let ch = input[i..].chars().next().unwrap();
        lit.push(ch);
        i += ch.len_utf8();
    }

    if !lit.is_empty() {
        tokens.push(Token::Literal(lit));
    }

    // Apply Liquid whitespace control ({{- and -}}) to adjacent literal segments
    for idx in 0..tokens.len() {
        let (trim_left, trim_right) = match &tokens[idx] {
            Token::Expr {
                trim_left,
                trim_right,
                ..
            } => (*trim_left, *trim_right),
            Token::Literal(_) => continue,
        };
        if trim_left && idx > 0 {
            if let Token::Literal(prev) = &mut tokens[idx - 1] {
                let trimmed_len = prev.trim_end().len();
                prev.truncate(trimmed_len);
            }
        }
        if trim_right && idx + 1 < tokens.len() {
            if let Token::Literal(next) = &mut tokens[idx + 1] {
                let trimmed = next.trim_start().to_owned();
                *next = trimmed;
            }
        }
    }

    tokens
}

/// Split text into words using `change-case` v5 rules:
/// - Splits on camelCase boundaries (`aB` -> `a`, `B`; `2B` -> `2`, `B`)
/// - Splits acronyms before words (`HTTPServer` -> `HTTP`, `Server`)
/// - Strips non-alphanumeric separators (`foo_bar-baz.qux` -> `foo`, `bar`, `baz`, `qux`)
pub fn split_case_words(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();

    for (i, &c) in chars.iter().enumerate() {
        if !(c.is_alphabetic() || c.is_numeric()) {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !current.is_empty() {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let boundary_lower_to_upper =
                (prev.is_lowercase() || prev.is_numeric()) && c.is_uppercase();
            let boundary_acronym_to_word =
                prev.is_uppercase() && c.is_uppercase() && next.is_some_and(|n| n.is_lowercase());
            if boundary_lower_to_upper || boundary_acronym_to_word {
                words.push(std::mem::take(&mut current));
            }
        }
        current.push(c);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn capitalize_word(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut out = first.to_uppercase().to_string();
            out.push_str(&chars.as_str().to_lowercase());
            out
        }
    }
}

fn normalize_filter_name(name: &str) -> String {
    name.chars()
        .filter(|&c| c != '_' && c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn apply_slice_indices(len: usize, start_arg: isize, length_arg: isize) -> (usize, usize) {
    if length_arg <= 0 || len == 0 {
        return (0, 0);
    }
    let len_i = len as isize;
    let mut start = if start_arg < 0 {
        len_i + start_arg
    } else {
        start_arg
    };
    let mut count = length_arg;
    if start < 0 {
        count += start;
        start = 0;
    }
    if count <= 0 || start >= len_i {
        return (0, 0);
    }
    let start_u = start as usize;
    let end_u = (start_u + count as usize).min(len);
    (start_u, end_u)
}

fn apply_filter(value: EvalValue, filter: &FilterCall) -> EvalValue {
    let key = normalize_filter_name(&filter.name);
    let arg = |idx: usize| filter.args.get(idx).map(String::as_str);

    match key.as_str() {
        // ---- All 12 `change-case` v5 functions (+ common aliases) ----
        "camelcase" | "camel" => {
            let words = split_case_words(&value.into_string());
            let mut out = String::new();
            for (i, w) in words.iter().enumerate() {
                if i == 0 {
                    out.push_str(&w.to_lowercase());
                } else {
                    out.push_str(&capitalize_word(w));
                }
            }
            EvalValue::Str(out)
        }
        "pascalcase" | "pascal" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(words.iter().map(|w| capitalize_word(w)).collect())
        }
        "snakecase" | "snake" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| w.to_lowercase())
                    .collect::<Vec<_>>()
                    .join("_"),
            )
        }
        "kebabcase" | "kebab" | "paramcase" | "param" | "slug" | "slugify" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| w.to_lowercase())
                    .collect::<Vec<_>>()
                    .join("-"),
            )
        }
        "capitalcase" | "capital" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| capitalize_word(w))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        }
        "constantcase" | "constant" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| w.to_uppercase())
                    .collect::<Vec<_>>()
                    .join("_"),
            )
        }
        "dotcase" | "dot" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| w.to_lowercase())
                    .collect::<Vec<_>>()
                    .join("."),
            )
        }
        "nocase" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| w.to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        }
        "pascalsnakecase" | "pascalsnake" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| capitalize_word(w))
                    .collect::<Vec<_>>()
                    .join("_"),
            )
        }
        "pathcase" | "path" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| w.to_lowercase())
                    .collect::<Vec<_>>()
                    .join("/"),
            )
        }
        "sentencecase" | "sentence" => {
            let words = split_case_words(&value.into_string());
            let out = words
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    if i == 0 {
                        capitalize_word(w)
                    } else {
                        w.to_lowercase()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            EvalValue::Str(out)
        }
        "traincase" | "train" | "headercase" | "header" => {
            let words = split_case_words(&value.into_string());
            EvalValue::Str(
                words
                    .iter()
                    .map(|w| capitalize_word(w))
                    .collect::<Vec<_>>()
                    .join("-"),
            )
        }

        // ---- Standard Shopify / Jekyll Liquid filters ----
        "upcase" | "uppercase" => EvalValue::Str(value.into_string().to_uppercase()),
        "downcase" | "lowercase" => EvalValue::Str(value.into_string().to_lowercase()),
        "capitalize" => EvalValue::Str(capitalize_word(&value.into_string())),
        "strip" | "trim" => EvalValue::Str(value.into_string().trim().to_owned()),
        "lstrip" => EvalValue::Str(value.into_string().trim_start().to_owned()),
        "rstrip" => EvalValue::Str(value.into_string().trim_end().to_owned()),
        "stripnewlines" => {
            let s = value.into_string();
            EvalValue::Str(s.replace(['\r', '\n'], ""))
        }
        "truncate" => {
            let s = value.into_string();
            let limit: isize = arg(0).and_then(|a| a.parse().ok()).unwrap_or(50);
            if limit <= 0 {
                return EvalValue::Str(String::new());
            }
            let limit = limit as usize;
            let ellipsis = arg(1).unwrap_or("...");
            let chars: Vec<char> = s.chars().collect();
            if chars.len() <= limit {
                return EvalValue::Str(s);
            }
            let ell_chars: Vec<char> = ellipsis.chars().collect();
            if ell_chars.len() >= limit {
                return EvalValue::Str(ell_chars.into_iter().take(limit).collect());
            }
            let take = limit - ell_chars.len();
            let mut out: String = chars.into_iter().take(take).collect();
            out.push_str(ellipsis);
            EvalValue::Str(out)
        }
        "truncatewords" => {
            let s = value.into_string();
            let limit: isize = arg(0).and_then(|a| a.parse().ok()).unwrap_or(15);
            if limit <= 0 {
                return EvalValue::Str(String::new());
            }
            let limit = limit as usize;
            let ellipsis = arg(1).unwrap_or("...");
            let words: Vec<&str> = s.split_whitespace().collect();
            if words.len() <= limit {
                EvalValue::Str(s)
            } else {
                let mut out = words[..limit].join(" ");
                out.push_str(ellipsis);
                EvalValue::Str(out)
            }
        }
        "replace" => {
            let s = value.into_string();
            let from = arg(0).unwrap_or("");
            let to = arg(1).unwrap_or("");
            if from.is_empty() {
                EvalValue::Str(s)
            } else {
                EvalValue::Str(s.replace(from, to))
            }
        }
        "replacefirst" => {
            let s = value.into_string();
            let from = arg(0).unwrap_or("");
            let to = arg(1).unwrap_or("");
            if from.is_empty() {
                EvalValue::Str(s)
            } else {
                EvalValue::Str(s.replacen(from, to, 1))
            }
        }
        "replacelast" => {
            let s = value.into_string();
            let from = arg(0).unwrap_or("");
            let to = arg(1).unwrap_or("");
            if from.is_empty() {
                EvalValue::Str(s)
            } else if let Some(pos) = s.rfind(from) {
                let mut out = String::with_capacity(s.len() - from.len() + to.len());
                out.push_str(&s[..pos]);
                out.push_str(to);
                out.push_str(&s[pos + from.len()..]);
                EvalValue::Str(out)
            } else {
                EvalValue::Str(s)
            }
        }
        "remove" => {
            let s = value.into_string();
            let target = arg(0).unwrap_or("");
            if target.is_empty() {
                EvalValue::Str(s)
            } else {
                EvalValue::Str(s.replace(target, ""))
            }
        }
        "removefirst" => {
            let s = value.into_string();
            let target = arg(0).unwrap_or("");
            if target.is_empty() {
                EvalValue::Str(s)
            } else {
                EvalValue::Str(s.replacen(target, "", 1))
            }
        }
        "removelast" => {
            let s = value.into_string();
            let target = arg(0).unwrap_or("");
            if target.is_empty() {
                EvalValue::Str(s)
            } else if let Some(pos) = s.rfind(target) {
                let mut out = String::with_capacity(s.len() - target.len());
                out.push_str(&s[..pos]);
                out.push_str(&s[pos + target.len()..]);
                EvalValue::Str(out)
            } else {
                EvalValue::Str(s)
            }
        }
        "prepend" => {
            let prefix = arg(0).unwrap_or("");
            let s = value.into_string();
            EvalValue::Str(format!("{prefix}{s}"))
        }
        "append" => {
            let suffix = arg(0).unwrap_or("");
            let s = value.into_string();
            EvalValue::Str(format!("{s}{suffix}"))
        }
        "default" => {
            if value.is_empty() {
                EvalValue::Str(arg(0).unwrap_or("").to_owned())
            } else {
                value
            }
        }
        "slice" => {
            let start: isize = arg(0).and_then(|a| a.parse().ok()).unwrap_or(0);
            let length: isize = arg(1).and_then(|a| a.parse().ok()).unwrap_or(1);
            match value {
                EvalValue::List(items) => {
                    let (lo, hi) = apply_slice_indices(items.len(), start, length);
                    EvalValue::List(items[lo..hi].to_vec())
                }
                EvalValue::Str(s) => {
                    let chars: Vec<char> = s.chars().collect();
                    let (lo, hi) = apply_slice_indices(chars.len(), start, length);
                    EvalValue::Str(chars[lo..hi].iter().collect())
                }
            }
        }
        "split" => {
            let s = value.into_string();
            match arg(0) {
                None => EvalValue::List(split_case_words(&s)),
                Some("") => EvalValue::List(s.chars().map(|c| c.to_string()).collect()),
                Some(sep) => EvalValue::List(s.split(sep).map(str::to_owned).collect()),
            }
        }
        "join" => {
            let glue = arg(0).unwrap_or(" ");
            match value {
                EvalValue::List(items) => EvalValue::Str(items.join(glue)),
                EvalValue::Str(s) => EvalValue::Str(s),
            }
        }
        "first" => match value {
            EvalValue::List(items) => EvalValue::Str(items.into_iter().next().unwrap_or_default()),
            EvalValue::Str(s) => {
                EvalValue::Str(s.chars().next().map(|c| c.to_string()).unwrap_or_default())
            }
        },
        "last" => match value {
            EvalValue::List(items) => EvalValue::Str(items.into_iter().last().unwrap_or_default()),
            EvalValue::Str(s) => EvalValue::Str(
                s.chars()
                    .next_back()
                    .map(|c| c.to_string())
                    .unwrap_or_default(),
            ),
        },
        "reverse" => match value {
            EvalValue::List(mut items) => {
                items.reverse();
                EvalValue::List(items)
            }
            EvalValue::Str(s) => EvalValue::Str(s.chars().rev().collect()),
        },
        "size" => match value {
            EvalValue::List(items) => EvalValue::Str(items.len().to_string()),
            EvalValue::Str(s) => EvalValue::Str(s.chars().count().to_string()),
        },
        "urlencode" => EvalValue::Str(percent_encode(&value.into_string())),
        "json" => {
            let s = value.into_string();
            EvalValue::Str(serde_json::to_string(&s).unwrap_or(s))
        }
        // Unknown filters gracefully pass the value through unchanged.
        _ => value,
    }
}

/// Extract unique Liquid variable names from a single string, preserving first-appearance order.
pub fn extract_variables(text: &str) -> Vec<String> {
    let mut vars = Vec::new();
    let mut seen = HashSet::new();
    extract_variables_into(text, &mut vars, &mut seen);
    vars
}

fn extract_variables_into(text: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    if !text.contains("{{") {
        return;
    }
    for token in tokenize(text) {
        if let Token::Expr {
            parsed:
                ParsedExpr {
                    base: BaseExpr::Variable(name),
                    ..
                },
            ..
        } = token
        {
            if seen.insert(name.clone()) {
                out.push(name);
            }
        }
    }
}

/// Extract unique Liquid variable names across all templatable fields in canonical form order.
pub fn extract_template_variables(fields: &SessionTemplateFields) -> Vec<String> {
    let mut vars = Vec::new();
    let mut seen = HashSet::new();
    for field in [
        &fields.session_name,
        &fields.root_dir,
        &fields.instructions,
        &fields.model,
        &fields.context_window,
        &fields.reasoning_effort,
        &fields.mode,
        &fields.mcp_servers,
        &fields.args,
    ] {
        extract_variables_into(field, &mut vars, &mut seen);
    }
    for row in &fields.env {
        extract_variables_into(&row.name, &mut vars, &mut seen);
        extract_variables_into(&row.value, &mut vars, &mut seen);
    }
    vars
}

/// Render a single Liquid template string with the supplied variable map.
pub fn render_template_str(text: &str, values: &BTreeMap<String, String>) -> String {
    if !text.contains("{{") && !text.contains("{%") {
        return text.to_owned();
    }
    let tokens = tokenize(text);
    let mut out = String::with_capacity(text.len());
    for token in tokens {
        match token {
            Token::Literal(s) => out.push_str(&s),
            Token::Expr { parsed, .. } => {
                let mut val = match parsed.base {
                    BaseExpr::Literal(s) => EvalValue::Str(s),
                    BaseExpr::Variable(name) => {
                        EvalValue::Str(values.get(&name).cloned().unwrap_or_default())
                    }
                };
                for filter in &parsed.filters {
                    val = apply_filter(val, filter);
                }
                out.push_str(&val.into_string());
            }
        }
    }
    out
}

/// Render all templatable fields of a `SessionTemplateFields` using the supplied variable values.
pub fn render_template_fields(
    fields: &SessionTemplateFields,
    values: &BTreeMap<String, String>,
) -> SessionTemplateFields {
    SessionTemplateFields {
        target_id: fields.target_id.clone(),
        session_name: render_template_str(&fields.session_name, values),
        tool: fields.tool,
        root_dir: render_template_str(&fields.root_dir, values),
        instructions: render_template_str(&fields.instructions, values),
        model: render_template_str(&fields.model, values),
        context_window: render_template_str(&fields.context_window, values),
        reasoning_effort: render_template_str(&fields.reasoning_effort, values),
        mode: render_template_str(&fields.mode, values),
        mcp_servers: render_template_str(&fields.mcp_servers, values),
        args: render_template_str(&fields.args, values),
        env: fields
            .env
            .iter()
            .map(|row| SessionTemplateEnvVar {
                name: render_template_str(&row.name, values),
                value: render_template_str(&row.value, values),
            })
            .collect(),
        proxy: fields.proxy.clone(),
        provider: fields.provider.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn plain_strings_pass_through_unchanged() {
        assert_eq!(extract_variables("Refactor billing"), Vec::<String>::new());
        assert_eq!(
            render_template_str("Refactor billing", &vars(&[])),
            "Refactor billing"
        );
        // Go template syntax starting with '.' is left untouched
        assert_eq!(
            extract_variables("docker ps --format '{{.Names}}'"),
            Vec::<String>::new()
        );
        assert_eq!(
            render_template_str("docker ps --format '{{.Names}}'", &vars(&[])),
            "docker ps --format '{{.Names}}'"
        );
        // Unclosed {{ is left untouched
        assert_eq!(render_template_str("hello {{ world", &vars(&[])), "hello {{ world");
    }

    #[test]
    fn liquid_pipes_and_example_syntax() {
        let m = vars(&[("name", "billing refactor")]);
        assert_eq!(
            render_template_str("{{ name | upcase | truncate: 10 }}", &m),
            "BILLING..."
        );
        assert_eq!(
            render_template_str("{{ name | upcase | truncate: 10, '' }}", &m),
            "BILLING RE"
        );
        assert_eq!(
            render_template_str("{{ name | capitalize }}", &m),
            "Billing refactor"
        );
        assert_eq!(
            render_template_str("{{ '  hello world  ' | strip | upcase }}", &vars(&[])),
            "HELLO WORLD"
        );
    }

    #[test]
    fn all_twelve_change_case_functions_and_aliases() {
        let m = vars(&[("x", "fooBar_baz HTTPServer")]);
        assert_eq!(render_template_str("{{ x | camelCase }}", &m), "fooBarBazHttpServer");
        assert_eq!(render_template_str("{{ x | camel_case }}", &m), "fooBarBazHttpServer");
        assert_eq!(render_template_str("{{ x | pascalCase }}", &m), "FooBarBazHttpServer");
        assert_eq!(render_template_str("{{ x | snakeCase }}", &m), "foo_bar_baz_http_server");
        assert_eq!(render_template_str("{{ x | kebabCase }}", &m), "foo-bar-baz-http-server");
        assert_eq!(render_template_str("{{ x | paramCase }}", &m), "foo-bar-baz-http-server");
        assert_eq!(render_template_str("{{ x | capitalCase }}", &m), "Foo Bar Baz Http Server");
        assert_eq!(render_template_str("{{ x | constantCase }}", &m), "FOO_BAR_BAZ_HTTP_SERVER");
        assert_eq!(render_template_str("{{ x | dotCase }}", &m), "foo.bar.baz.http.server");
        assert_eq!(render_template_str("{{ x | noCase }}", &m), "foo bar baz http server");
        assert_eq!(
            render_template_str("{{ x | pascalSnakeCase }}", &m),
            "Foo_Bar_Baz_Http_Server"
        );
        assert_eq!(render_template_str("{{ x | pathCase }}", &m), "foo/bar/baz/http/server");
        assert_eq!(render_template_str("{{ x | sentenceCase }}", &m), "Foo bar baz http server");
        assert_eq!(render_template_str("{{ x | trainCase }}", &m), "Foo-Bar-Baz-Http-Server");
        assert_eq!(render_template_str("{{ x | headerCase }}", &m), "Foo-Bar-Baz-Http-Server");
        // split without arg splits words like change-case split()
        assert_eq!(
            render_template_str("{{ x | split | join: ':' }}", &m),
            "foo:Bar:baz:HTTP:Server"
        );
    }

    #[test]
    fn liquid_string_and_list_filters() {
        let m = vars(&[
            ("s", "a,b,c"),
            ("empty_var", ""),
            ("text", "  hello\nworld  "),
            ("path", "feat/my app & more"),
        ]);
        assert_eq!(
            render_template_str("{{ s | split: ',' | reverse | join: '-' }}", &m),
            "c-b-a"
        );
        assert_eq!(render_template_str("{{ s | split: ',' | first }}", &m), "a");
        assert_eq!(render_template_str("{{ s | split: ',' | last }}", &m), "c");
        assert_eq!(render_template_str("{{ s | split: ',' | size }}", &m), "3");
        assert_eq!(
            render_template_str("{{ empty_var | default: 'fallback' }}", &m),
            "fallback"
        );
        assert_eq!(
            render_template_str("{{ missing | default: '500k' }}", &m),
            "500k"
        );
        assert_eq!(
            render_template_str("{{ text | strip | strip_newlines | replace: 'hello', 'hi' }}", &m),
            "hiworld"
        );
        assert_eq!(
            render_template_str("{{ 'aaa' | replace_first: 'a', 'b' | replace_last: 'a', 'c' }}", &m),
            "bac"
        );
        assert_eq!(
            render_template_str("{{ 'foo-bar-foo' | remove_first: 'foo' | remove_last: 'foo' }}", &m),
            "-bar-"
        );
        assert_eq!(
            render_template_str("{{ 'core' | prepend: 'app-' | append: '-svc' }}", &m),
            "app-core-svc"
        );
        assert_eq!(render_template_str("{{ 'abcdef' | slice: 1, 3 }}", &m), "bcd");
        assert_eq!(render_template_str("{{ 'abcdef' | slice: -2, 2 }}", &m), "ef");
        assert_eq!(
            render_template_str("{{ 'one two three four' | truncatewords: 2 }}", &m),
            "one two..."
        );
        assert_eq!(
            render_template_str("{{ path | url_encode }}", &m),
            "feat%2Fmy%20app%20%26%20more"
        );
        assert_eq!(
            render_template_str("{{ 'a \"b\"' | json }}", &m),
            "\"a \\\"b\\\"\""
        );
        // Quoted delimiter inside filter argument
        assert_eq!(
            render_template_str("{{ 'a|b,c:d' | replace: '|', '/' }}", &m),
            "a/b,c:d"
        );
        // Unknown filter is a graceful no-op
        assert_eq!(render_template_str("{{ 'ok' | nonexistent_filter }}", &m), "ok");
    }

    #[test]
    fn whitespace_control_and_raw_blocks() {
        let m = vars(&[("name", "api")]);
        assert_eq!(
            render_template_str("prefix   {{- name -}}   suffix", &m),
            "prefixapisuffix"
        );
        assert_eq!(
            render_template_str("{% raw %}{{ name | upcase }}{% endraw %} -> {{ name | upcase }}", &m),
            "{{ name | upcase }} -> API"
        );
        assert_eq!(
            extract_variables("{% raw %}{{ ignored }}{% endraw %} {{ kept | kebabCase }}"),
            vec!["kept".to_owned()]
        );
    }

    #[test]
    fn extracts_unique_variables_across_all_fields_in_order() {
        let fields = SessionTemplateFields {
            session_name: "{{ ticket | upcase }} - {{ feature | capitalCase }}".into(),
            root_dir: "~/dev/{{ repo | kebabCase }}".into(),
            instructions: "Implement {{ feature }} for {{ ticket }} in {{ repo }}.".into(),
            model: "{{ model | default: 'gpt-5' }}".into(),
            context_window: "{{ ctx | default: '500k' }}".into(),
            reasoning_effort: "{{ effort | downcase }}".into(),
            mode: "{{ mode }}".into(),
            mcp_servers: r#"{"docs":{"type":"http","url":"https://{{ env }}.example.com/mcp"}}"#.into(),
            args: "--tag {{ ticket | kebabCase }}".into(),
            env: vec![SessionTemplateEnvVar {
                name: "{{ env | constantCase }}_TOKEN".into(),
                value: "{{ token }}".into(),
            }],
            ..Default::default()
        };
        assert_eq!(
            extract_template_variables(&fields),
            vec!["ticket", "feature", "repo", "model", "ctx", "effort", "mode", "env", "token"]
        );

        let rendered = render_template_fields(
            &fields,
            &vars(&[
                ("ticket", "eng-42"),
                ("feature", "session templates"),
                ("repo", "Outpost App"),
                ("effort", "HIGH"),
                ("mode", "code"),
                ("env", "staging"),
                ("token", "secret"),
            ]),
        );
        assert_eq!(rendered.session_name, "ENG-42 - Session Templates");
        assert_eq!(rendered.root_dir, "~/dev/outpost-app");
        assert_eq!(
            rendered.instructions,
            "Implement session templates for eng-42 in Outpost App."
        );
        assert_eq!(rendered.model, "gpt-5");
        assert_eq!(rendered.context_window, "500k");
        assert_eq!(rendered.reasoning_effort, "high");
        assert_eq!(
            rendered.mcp_servers,
            r#"{"docs":{"type":"http","url":"https://staging.example.com/mcp"}}"#
        );
        assert_eq!(rendered.args, "--tag eng-42");
        assert_eq!(rendered.env[0].name, "STAGING_TOKEN");
        assert_eq!(rendered.env[0].value, "secret");
    }

    #[test]
    fn template_input_validation_allows_liquid_and_checks_static_json() {
        let valid_liquid = SessionTemplateInput {
            name: "  Bugfix template  ".into(),
            description: "Quick bugfix".into(),
            fields: SessionTemplateFields {
                session_name: "{{ ticket | upcase }} - {{ name | kebabCase | truncate: 40 }}".into(),
                root_dir: "~/dev/{{ repo | kebabCase }}".into(),
                mcp_servers: r#"{"api":{"type":"http","url":"https://{{ host }}/mcp"}}"#.into(),
                env: vec![SessionTemplateEnvVar {
                    name: "{{ prefix | constantCase }}_KEY".into(),
                    value: "{{ key }}".into(),
                }],
                ..Default::default()
            },
        };
        let norm = valid_liquid.normalized().unwrap();
        assert_eq!(norm.name, "Bugfix template");

        let bad_json = SessionTemplateInput {
            name: "Bad JSON".into(),
            description: String::new(),
            fields: SessionTemplateFields {
                mcp_servers: "{ invalid json".into(),
                ..Default::default()
            },
        };
        assert_eq!(bad_json.validate().unwrap_err().details.field, Some(ErrorField::McpServers));

        let blank_name = SessionTemplateInput {
            name: "   ".into(),
            ..Default::default()
        };
        assert_eq!(blank_name.validate().unwrap_err().details.field, Some(ErrorField::Name));
    }
}

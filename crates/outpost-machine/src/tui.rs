//! Zero-dependency raw-mode ANSI interactive TUI for `outpost new`.
//!
//! Runs inside the alternate screen buffer and always restores terminal mode on drop.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::state::{expand_home_path, home_dir};
use outpost_protocol::harness::{preview_start_command, HarnessId};
use outpost_protocol::provider::{
    effective_provider_model, provider_model_warning, provider_requires_model,
    provider_supports_tool, ProviderView,
};
use outpost_protocol::proxy::{ProxyType, ProxyView};
use std::collections::BTreeMap;
use std::io::IsTerminal;
#[cfg(unix)]
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug)]
pub struct NewSessionDraft {
    pub name: String,
    pub tool: HarnessId,
    pub root_dir: String,
    pub create_directory: bool,
    pub provider_id: Option<String>,
    pub proxy_id: Option<String>,
    pub instructions: String,
    pub model: String,
    pub context_window: String,
    pub reasoning_effort: String,
    pub mode: String,
    pub args: String,
    pub env_text: String,
    pub mcp_text: String,
    pub copy_from_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldId {
    Name,
    Tool,
    RootDir,
    CreateDirectory,
    Provider,
    Proxy,
    CopyFrom,
    Instructions,
    Advanced,
    Model,
    ContextWindow,
    ReasoningEffort,
    Mode,
    Args,
    EnvText,
    McpText,
    Submit,
}

#[cfg(unix)]
impl FieldId {
    fn is_text(self) -> bool {
        matches!(
            self,
            Self::Name
                | Self::RootDir
                | Self::Instructions
                | Self::Model
                | Self::ContextWindow
                | Self::ReasoningEffort
                | Self::Mode
                | Self::Args
                | Self::EnvText
                | Self::McpText
        )
    }
}

pub type DraftValidator<'a> = &'a dyn Fn(&NewSessionDraft) -> Option<(Option<FieldId>, String)>;

pub struct TuiOptions<'a> {
    pub initial: NewSessionDraft,
    pub initial_cwd: &'a Path,
    pub installed_tools: &'a [HarnessId],
    pub missing_tools: &'a [HarnessId],
    pub existing_sessions: &'a [StoredSession],
    pub providers: &'a [ProviderView],
    pub proxies: &'a [ProxyView],
    pub default_name_for_dir: &'a dyn Fn(&Path) -> String,
    pub validate: DraftValidator<'a>,
    pub format_env: &'a dyn Fn(&BTreeMap<String, String>) -> String,
}

mod layout {
    use super::*;

    pub const RESET: &str = "\x1b[0m";
    pub const BOLD: &str = "\x1b[1m";
    pub const DIM: &str = "\x1b[2m";
    pub const FG: &str = "\x1b[38;5;252m";
    pub const MUTED: &str = "\x1b[38;5;244m";
    pub const BORDER: &str = "\x1b[38;5;239m";
    pub const ACCENT: &str = "\x1b[38;5;75m";
    pub const ACCENT_BG: &str = "\x1b[48;5;24m";
    pub const GREEN: &str = "\x1b[38;5;114m";
    pub const AMBER: &str = "\x1b[38;5;214m";
    pub const RED: &str = "\x1b[38;5;203m";
    pub const INVERT_ACCENT: &str = "\x1b[1;30;48;5;75m";

    const FOOTER_FULL: &str =
        "Tab/↑↓ move · ←→/Space select · Enter next/submit · Ctrl-S create · Esc quit";
    const FOOTER_MED: &str = "↑↓ move · ←→ select · Enter next · Ctrl-S create · Esc quit";
    const FOOTER_SHORT: &str = "↑↓ move · ←→ pick · ^S create · Esc quit";

    pub fn abbreviate_home_path(path: &Path) -> String {
        let home = home_dir();
        if !home.as_os_str().is_empty()
            && let Ok(rel) = path.strip_prefix(&home)
        {
            if rel.as_os_str().is_empty() {
                return "~".to_owned();
            }
            return format!("~/{}", rel.to_string_lossy());
        }
        path.to_string_lossy().into_owned()
    }

    pub fn compatible_providers(
        providers: &[ProviderView],
        tool: HarnessId,
    ) -> Vec<&ProviderView> {
        providers
            .iter()
            .filter(|p| provider_supports_tool(p.api, tool))
            .collect()
    }

    fn proxy_short_endpoint(proxy: &ProxyView) -> String {
        let scheme = match (proxy.kind, proxy.tls) {
            (ProxyType::Socks5, _) => "socks5",
            (ProxyType::Http, true) => "https",
            (ProxyType::Http, false) => "http",
        };
        format!("{scheme}://{}:{}", proxy.host, proxy.port)
    }

    pub fn show_create_dir_row(draft: &NewSessionDraft, cwd: &Path) -> bool {
        !dir_exists(&draft.root_dir, cwd)
    }

    fn count_advanced_set(draft: &NewSessionDraft) -> usize {
        [
            !draft.model.trim().is_empty(),
            !draft.context_window.trim().is_empty(),
            !draft.reasoning_effort.trim().is_empty(),
            !draft.mode.trim().is_empty(),
            !draft.args.trim().is_empty(),
            !draft.env_text.trim().is_empty(),
            !draft.mcp_text.trim().is_empty(),
        ]
        .into_iter()
        .filter(|&b| b)
        .count()
    }

    pub fn char_display_width(ch: char) -> usize {
        let cp = ch as u32;
        if cp < 0x20 || cp == 0x7F {
            return 0;
        }
        if matches!(
            cp,
            0x0300..=0x036F
                | 0x1AB0..=0x1AFF
                | 0x1DC0..=0x1DFF
                | 0x200B..=0x200F
                | 0x20D0..=0x20FF
                | 0xFE00..=0xFE0F
                | 0xFE20..=0xFE2F
        ) {
            return 0;
        }
        if matches!(
            cp,
            0x1100..=0x115F
                | 0x2329..=0x232A
                | 0x2E80..=0x303E
                | 0x3040..=0xA4CF
                | 0xAC00..=0xD7A3
                | 0xF900..=0xFAFF
                | 0xFE10..=0xFE19
                | 0xFE30..=0xFE6F
                | 0xFF00..=0xFF60
                | 0xFFE0..=0xFFE6
                | 0x1F300..=0x1FAFF
                | 0x20000..=0x3FFFD
        ) {
            return 2;
        }
        1
    }

    pub fn str_display_width(text: &str) -> usize {
        text.chars().map(char_display_width).sum()
    }

    pub fn resolve_dir(raw: &str, cwd: &Path) -> Option<PathBuf> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let expanded = expand_home_path(trimmed);
        let abs = if expanded.is_absolute() {
            expanded
        } else {
            cwd.join(expanded)
        };
        Some(crate::harnesses::normalize_lexical(&abs))
    }

    pub fn dir_exists(raw: &str, cwd: &Path) -> bool {
        resolve_dir(raw, cwd).is_some_and(|p| p.is_dir())
    }

    pub fn truncate_str(text: &str, max_width: usize) -> String {
        if max_width == 0 {
            return String::new();
        }
        if str_display_width(text) <= max_width {
            return text.to_owned();
        }
        if max_width == 1 {
            return "…".into();
        }
        let target = max_width - 1;
        let mut out = String::new();
        let mut used = 0usize;
        for ch in text.chars() {
            let w = char_display_width(ch);
            if used + w > target {
                break;
            }
            out.push(ch);
            used += w;
        }
        out.push('…');
        out
    }

    pub fn visible_width(ansi: &str) -> usize {
        let mut len = 0usize;
        let mut chars = ansi.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                continue;
            }
            len += char_display_width(ch);
        }
        len
    }

    pub fn truncate_ansi(ansi: &str, max_width: usize) -> String {
        if max_width == 0 {
            return String::new();
        }
        let mut out = String::with_capacity(ansi.len());
        let mut used = 0usize;
        let mut truncated = false;
        let mut chars = ansi.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                out.push(ch);
                if chars.peek() == Some(&'[') {
                    out.push(chars.next().unwrap());
                    for c in chars.by_ref() {
                        out.push(c);
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                continue;
            }
            let w = char_display_width(ch);
            if used + w > max_width {
                truncated = true;
                break;
            }
            out.push(ch);
            used += w;
        }
        if truncated {
            out.push_str(RESET);
        }
        out
    }

    pub fn pad_box_line(content: &str, inner: usize, pad_x: usize) -> String {
        let side = " ".repeat(pad_x);
        let used = visible_width(content);
        if used > inner {
            let clipped = truncate_ansi(content, inner);
            let pad = inner.saturating_sub(visible_width(&clipped));
            format!("{BORDER}│{RESET}{side}{clipped}{}{side}{BORDER}│{RESET}", " ".repeat(pad))
        } else {
            let pad = inner - used;
            format!("{BORDER}│{RESET}{side}{content}{}{side}{BORDER}│{RESET}", " ".repeat(pad))
        }
    }

    fn divider_with_hint(total_bar: usize, hint: Option<&str>) -> String {
        if let Some(h) = hint {
            let tag = format!(" {h} ");
            let tag_w = str_display_width(&tag);
            if tag_w + 4 <= total_bar {
                let left = (total_bar - tag_w) / 2;
                let right = total_bar - tag_w - left;
                return format!(
                    "{BORDER}├{}{MUTED}{tag}{BORDER}{}┤{RESET}",
                    "─".repeat(left),
                    "─".repeat(right)
                );
            }
        }
        format!("{BORDER}├{}┤{RESET}", "─".repeat(total_bar))
    }

    #[derive(Debug, Clone)]
    pub struct RenderedFrame {
        pub box_cols: usize,
        pub left_pad: usize,
        pub top_pad: usize,
        pub lines: Vec<String>,
    }

    pub fn compute_box_cols(term_cols: usize) -> usize {
        if term_cols >= 88 {
            term_cols.saturating_sub(4).min(108)
        } else if term_cols >= 76 {
            term_cols.saturating_sub(2)
        } else {
            term_cols.max(24)
        }
    }

    pub fn render_text_input(
        value: &str,
        cursor: usize,
        width: usize,
        focused: bool,
        placeholder: &str,
    ) -> String {
        let view_w = width.max(1);
        let chars: Vec<char> = value.chars().collect();
        let clamped = cursor.min(chars.len());
        if chars.is_empty() && !focused {
            return format!("{DIM}{}{RESET}", truncate_str(placeholder, view_w));
        }
        if !focused {
            if str_display_width(value) <= view_w {
                return format!("{FG}{value}{RESET}");
            }
            // Show tail with leading ellipsis if the cursor was near the end, otherwise head.
            let prefix_w: usize = chars[..clamped].iter().map(|&c| char_display_width(c)).sum();
            if prefix_w >= view_w && view_w >= 2 {
                let mut tail_chars = Vec::new();
                let mut used = 0usize;
                let budget = view_w - 1;
                for &c in chars[..clamped].iter().rev() {
                    let w = char_display_width(c);
                    if used + w > budget {
                        break;
                    }
                    tail_chars.push(c);
                    used += w;
                }
                tail_chars.reverse();
                let body: String = tail_chars.into_iter().collect();
                return format!("{FG}…{body}{RESET}");
            }
            return format!("{FG}{}{RESET}", truncate_str(value, view_w));
        }

        let at = chars.get(clamped).copied().unwrap_or(' ');
        let at_w = char_display_width(at).max(1);
        let mut before_chars = Vec::new();
        let mut before_w = 0usize;
        let max_before_w = view_w.saturating_sub(at_w);
        for &c in chars[..clamped].iter().rev() {
            let w = char_display_width(c);
            if before_w + w > max_before_w {
                break;
            }
            before_chars.push(c);
            before_w += w;
        }
        before_chars.reverse();
        let before: String = before_chars.into_iter().collect();

        let mut after = String::new();
        let mut used = before_w + at_w;
        if clamped < chars.len() {
            for &c in &chars[clamped + 1..] {
                let w = char_display_width(c);
                if used + w > view_w {
                    break;
                }
                after.push(c);
                used += w;
            }
        }
        let tail = if chars.is_empty() && !placeholder.is_empty() {
            format!("{DIM}{}{RESET}", truncate_str(placeholder, view_w.saturating_sub(at_w)))
        } else {
            String::new()
        };
        format!("{FG}{before}\x1b[7m{at}\x1b[27m{FG}{after}{tail}{RESET}")
    }

    /// Wrap installed harness pills into one or more rows that each fit within `max_width`.
    /// Every pill uses a fixed `" {label} "` slot width so moving selection with `←`/`→`
    /// never shifts neighboring pills or alters line breaks.
    pub fn wrap_tool_pills(
        tools: &[HarnessId],
        selected: HarnessId,
        focused: bool,
        max_width: usize,
    ) -> Vec<String> {
        if tools.is_empty() {
            return vec![String::new()];
        }
        let max_label_w = max_width.saturating_sub(2).max(1);
        let mut rows: Vec<String> = Vec::new();
        let mut cur_row = String::new();
        let mut cur_w = 0usize;

        for &id in tools {
            let lbl = truncate_str(id.label(), max_label_w);
            let pill_w = str_display_width(&lbl) + 2;
            let pill = if selected == id && focused {
                format!("{INVERT_ACCENT} {lbl} {RESET}")
            } else if selected == id {
                format!("{ACCENT_BG}{BOLD}{FG} {lbl} {RESET}")
            } else {
                format!(" {MUTED}{lbl}{RESET} ")
            };

            if cur_w > 0 && cur_w + pill_w > max_width {
                rows.push(std::mem::take(&mut cur_row));
                cur_w = 0;
            }
            cur_row.push_str(&pill);
            cur_w += pill_w;
        }
        if !cur_row.is_empty() || rows.is_empty() {
            rows.push(cur_row);
        }
        rows
    }

    pub fn render_frame(
        opts: &TuiOptions<'_>,
        draft: &NewSessionDraft,
        focused: FieldId,
        advanced_open: bool,
        cursors: &[usize; 10],
        error: &str,
        term_size: (usize, usize),
    ) -> RenderedFrame {
        let (term_cols, term_rows) = term_size;
        let box_cols = compute_box_cols(term_cols);
        let pad_x = if box_cols >= 86 { 2usize } else { 1usize };
        let inner = box_cols.saturating_sub(2 + pad_x * 2);
        let bar_w = box_cols.saturating_sub(2);
        let label_w = if inner < 48 { 13usize } else { 14usize };
        let input_w = inner.saturating_sub(label_w + 3).max(8);
        let top_bar = "─".repeat(bar_w);
        let pad_line = |content: &str| pad_box_line(content, inner, pad_x);

        let title_prefix =
            format!("{BOLD}{ACCENT}Outpost{RESET} {MUTED}·{RESET} {BOLD}{FG}New session{RESET}");
        let title_w = visible_width(&title_prefix);
        let header_cwd_budget = inner.saturating_sub(title_w + 2);
        let header = if header_cwd_budget >= 4 {
            let cwd_disp = truncate_str(&abbreviate_home_path(opts.initial_cwd), header_cwd_budget);
            let gap = inner.saturating_sub(title_w + str_display_width(&cwd_disp));
            format!("{title_prefix}{}{MUTED}{cwd_disp}{RESET}", " ".repeat(gap))
        } else {
            truncate_ansi(&title_prefix, inner)
        };
        let header_lines = vec![
            format!("{BORDER}╭{top_bar}╮{RESET}"),
            pad_line(&header),
        ];

        // Form body lines tagged with their FieldId so short terminals can scroll
        // cleanly while keeping the focused field in view.
        let mut body: Vec<(Option<FieldId>, String)> = Vec::new();
        let spacious_v = term_rows >= 24;
        if spacious_v {
            body.push((None, pad_line("")));
        }

        let push_row = |body: &mut Vec<(Option<FieldId>, String)>,
                        id: FieldId,
                        label: &str,
                        content: &str| {
            let active = focused == id;
            let marker = if active { format!("{ACCENT}▸{RESET}") } else { " ".into() };
            let lbl = if active {
                format!("{BOLD}{ACCENT}{label:<label_w$}{RESET}")
            } else {
                format!("{MUTED}{label:<label_w$}{RESET}")
            };
            body.push((Some(id), pad_line(&format!("{marker} {lbl} {content}"))));
        };
        let cont_prefix = " ".repeat(label_w + 2);

        let dup = opts
            .existing_sessions
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(draft.name.trim()));
        let name_badge = if dup { format!(" {RED}exists{RESET}") } else { String::new() };
        let name_badge_w = if dup { 7 } else { 0 };
        let name_w = input_w.saturating_sub(name_badge_w).max(4);
        push_row(
            &mut body,
            FieldId::Name,
            "Name",
            &format!(
                "{}{name_badge}",
                render_text_input(&draft.name, cursors[0], name_w, focused == FieldId::Name, "Refactor billing")
            ),
        );

        let tool_rows = wrap_tool_pills(
            opts.installed_tools,
            draft.tool,
            focused == FieldId::Tool,
            input_w,
        );
        push_row(&mut body, FieldId::Tool, "Coding tool", &tool_rows[0]);
        for row in &tool_rows[1..] {
            body.push((Some(FieldId::Tool), pad_line(&format!("{cont_prefix} {row}"))));
        }
        if focused == FieldId::Tool {
            if !draft.tool.supports_terminal() {
                body.push((
                    Some(FieldId::Tool),
                    pad_line(&format!(
                        "{cont_prefix} {DIM}{}{RESET}",
                        truncate_str("Runs over ACP (Outpost Chat)", input_w)
                    )),
                ));
            }
            if !opts.missing_tools.is_empty() {
                let missing = format!(
                    "Not installed: {}",
                    opts.missing_tools.iter().map(|t| t.label()).collect::<Vec<_>>().join(", ")
                );
                body.push((
                    Some(FieldId::Tool),
                    pad_line(&format!("{cont_prefix} {DIM}{}{RESET}", truncate_str(&missing, input_w))),
                ));
            }
        }

        let resolved_dir = resolve_dir(&draft.root_dir, opts.initial_cwd);
        let exists = resolved_dir.as_ref().is_some_and(|p| p.is_dir());
        let (dir_status, dir_badge_w) = if draft.root_dir.trim().is_empty() {
            (String::new(), 0usize)
        } else if exists {
            (format!(" {GREEN}exists{RESET}"), 7usize)
        } else if draft.create_directory {
            (format!(" {AMBER}new{RESET}"), 4usize)
        } else {
            (format!(" {RED}missing{RESET}"), 8usize)
        };
        let dir_w = input_w.saturating_sub(dir_badge_w).max(4);
        push_row(
            &mut body,
            FieldId::RootDir,
            "Directory",
            &format!(
                "{}{dir_status}",
                render_text_input(&draft.root_dir, cursors[1], dir_w, focused == FieldId::RootDir, "/path/to/project")
            ),
        );
        if focused == FieldId::RootDir
            && let Some(ref dir_path) = resolved_dir
        {
            let matching: Vec<&str> = opts
                .existing_sessions
                .iter()
                .filter(|s| crate::harnesses::normalize_lexical(Path::new(&s.root_dir)) == *dir_path)
                .map(|s| s.name.as_str())
                .collect();
            if !matching.is_empty() {
                let note = format!("Existing in dir: {}", matching.join(", "));
                body.push((
                    Some(FieldId::RootDir),
                    pad_line(&format!("{cont_prefix} {DIM}{}{RESET}", truncate_str(&note, input_w))),
                ));
            }
        }

        if show_create_dir_row(draft, opts.initial_cwd) {
            let chk = if draft.create_directory {
                format!("{ACCENT}[x]{RESET}")
            } else {
                format!("{MUTED}[ ]{RESET}")
            };
            let create_lbl = truncate_str(
                "Create directory if it does not exist",
                input_w.saturating_sub(4),
            );
            push_row(
                &mut body,
                FieldId::CreateDirectory,
                "Create dir",
                &format!("{chk} {FG}{create_lbl}{RESET}"),
            );
        }

        let selected_provider = draft
            .provider_id
            .as_deref()
            .and_then(|id| opts.providers.iter().find(|p| p.id == id));

        if !opts.providers.is_empty() {
            let compat = compatible_providers(opts.providers, draft.tool);
            let prov_budget = if focused == FieldId::Provider && !compat.is_empty() {
                input_w.saturating_sub(4).max(4)
            } else {
                input_w
            };
            let (prov_lbl, prov_subline) = match selected_provider {
                Some(p) => {
                    let warn = provider_model_warning(
                        p.model.as_deref(),
                        p.api,
                        draft.tool,
                        Some(&draft.model),
                    );
                    let suffix_plain = if warn.is_some() {
                        Some((" · model required".to_owned(), AMBER))
                    } else {
                        p.model
                            .as_deref()
                            .map(|m| (format!(" · {m}"), MUTED))
                    };
                    let styled = if let Some((ref suf, col)) = suffix_plain {
                        let suf_w = str_display_width(suf);
                        if suf_w + 6 <= prov_budget {
                            let name_part = truncate_str(&p.name, prov_budget - suf_w);
                            format!("{FG}{name_part}{RESET}{col}{suf}{RESET}")
                        } else {
                            format!("{FG}{}{RESET}", truncate_str(&p.name, prov_budget))
                        }
                    } else {
                        format!("{FG}{}{RESET}", truncate_str(&p.name, prov_budget))
                    };
                    let sub = if warn.is_some() {
                        Some((
                            AMBER,
                            format!(
                                "Set a Model under Advanced (required for {})",
                                draft.tool.label()
                            ),
                        ))
                    } else if focused == FieldId::Provider {
                        Some((DIM, p.summary()))
                    } else {
                        None
                    };
                    (styled, sub)
                }
                None if compat.is_empty() => (
                    format!(
                        "{DIM}{}{RESET}",
                        truncate_str(&format!("Default (none for {})", draft.tool.label()), prov_budget)
                    ),
                    None,
                ),
                None => {
                    let count_note = if focused == FieldId::Provider {
                        let n = compat.len();
                        let plural = if n == 1 { "" } else { "s" };
                        Some((
                            DIM,
                            format!("{n} compatible provider{plural} available for {}", draft.tool.label()),
                        ))
                    } else {
                        None
                    };
                    (
                        format!("{DIM}{}{RESET}", truncate_str("Default (built-in)", prov_budget)),
                        count_note,
                    )
                }
            };
            let prov_body = if focused == FieldId::Provider && !compat.is_empty() {
                format!("{ACCENT}‹ {RESET}{prov_lbl}{ACCENT} ›{RESET}")
            } else {
                prov_lbl
            };
            push_row(&mut body, FieldId::Provider, "Provider", &prov_body);
            if let Some((col, sub)) = prov_subline {
                body.push((
                    Some(FieldId::Provider),
                    pad_line(&format!("{cont_prefix} {col}{}{RESET}", truncate_str(&sub, input_w))),
                ));
            }
        }

        let selected_proxy = draft
            .proxy_id
            .as_deref()
            .and_then(|id| opts.proxies.iter().find(|p| p.id == id));

        if !opts.proxies.is_empty() {
            let proxy_budget = if focused == FieldId::Proxy {
                input_w.saturating_sub(4).max(4)
            } else {
                input_w
            };
            let (proxy_lbl, proxy_sub) = match selected_proxy {
                Some(p) => {
                    let ep = format!("  {}", proxy_short_endpoint(p));
                    let ep_w = str_display_width(&ep);
                    let styled = if ep_w + 4 <= proxy_budget {
                        let name_part = truncate_str(&p.name, proxy_budget - ep_w);
                        format!("{FG}{name_part}{RESET}{MUTED}{ep}{RESET}")
                    } else {
                        format!("{FG}{}{RESET}", truncate_str(&p.name, proxy_budget))
                    };
                    let mut extra = Vec::new();
                    if let Some(ref user) = p.username {
                        extra.push(format!("signs in as {user}"));
                    }
                    if p.skip_tls_verify {
                        extra.push("certificate not checked".to_owned());
                    }
                    let sub = (focused == FieldId::Proxy && !extra.is_empty())
                        .then(|| extra.join(" · "));
                    (styled, sub)
                }
                None => (
                    format!("{DIM}{}{RESET}", truncate_str("Direct (no proxy)", proxy_budget)),
                    None,
                ),
            };
            let proxy_body = if focused == FieldId::Proxy {
                format!("{ACCENT}‹ {RESET}{proxy_lbl}{ACCENT} ›{RESET}")
            } else {
                proxy_lbl
            };
            push_row(&mut body, FieldId::Proxy, "Proxy", &proxy_body);
            if let Some(sub) = proxy_sub {
                body.push((
                    Some(FieldId::Proxy),
                    pad_line(&format!("{cont_prefix} {DIM}{}{RESET}", truncate_str(&sub, input_w))),
                ));
            }
        }

        if !opts.existing_sessions.is_empty() {
            let cur = draft
                .copy_from_id
                .as_deref()
                .and_then(|id| opts.existing_sessions.iter().find(|s| s.id == id));
            let copy_budget = if focused == FieldId::CopyFrom {
                input_w.saturating_sub(4).max(4)
            } else {
                input_w
            };
            let copy_lbl = match cur {
                Some(s) => format!(
                    "{FG}{}{RESET}",
                    truncate_str(&format!("{} · {}", s.name, s.tool.label()), copy_budget)
                ),
                None => format!("{DIM}{}{RESET}", truncate_str("None (start empty)", copy_budget)),
            };
            let copy_body = if focused == FieldId::CopyFrom {
                format!("{ACCENT}‹ {RESET}{copy_lbl}{ACCENT} ›{RESET}")
            } else {
                copy_lbl
            };
            push_row(&mut body, FieldId::CopyFrom, "Copy settings", &copy_body);
        }

        push_row(
            &mut body,
            FieldId::Instructions,
            "Instructions",
            &render_text_input(
                &draft.instructions,
                cursors[2],
                input_w,
                focused == FieldId::Instructions,
                "Optional standing instructions",
            ),
        );

        let adv_count = count_advanced_set(draft);
        let adv_full = "▸ Show advanced options (model, context, effort, mode, args, env, MCP)";
        let adv_body = if advanced_open {
            format!("{MUTED}{}{RESET}", truncate_str("▾ Hide advanced options", input_w))
        } else if adv_count > 0 {
            let lbl = format!("▸ Show advanced options ({adv_count} set)");
            format!("{FG}{}{RESET}", truncate_str(&lbl, input_w))
        } else if str_display_width(adv_full) <= input_w {
            format!("{MUTED}{adv_full}{RESET}")
        } else {
            format!("{MUTED}{}{RESET}", truncate_str("▸ Show advanced options", input_w))
        };
        push_row(&mut body, FieldId::Advanced, "Advanced", &adv_body);

        if advanced_open {
            let model_placeholder = match selected_provider {
                Some(p) if p.model.is_some() => {
                    format!("Provider default: {}", p.model.as_deref().unwrap_or(""))
                }
                Some(p) if provider_requires_model(p.api, draft.tool) => {
                    "Required for this provider".to_owned()
                }
                _ => "Default model".to_owned(),
            };
            push_row(&mut body, FieldId::Model, "Model", &render_text_input(&draft.model, cursors[3], input_w, focused == FieldId::Model, &model_placeholder));
            push_row(&mut body, FieldId::ContextWindow, "Max context", &render_text_input(&draft.context_window, cursors[4], input_w, focused == FieldId::ContextWindow, "Tool default (e.g. 200k, 1M)"));
            push_row(&mut body, FieldId::ReasoningEffort, "Effort", &render_text_input(&draft.reasoning_effort, cursors[5], input_w, focused == FieldId::ReasoningEffort, "Tool default (e.g. low, high, max)"));
            push_row(&mut body, FieldId::Mode, "Mode", &render_text_input(&draft.mode, cursors[6], input_w, focused == FieldId::Mode, "Default mode"));
            push_row(&mut body, FieldId::Args, "CLI args", &render_text_input(&draft.args, cursors[7], input_w, focused == FieldId::Args, "Extra arguments"));
            push_row(&mut body, FieldId::EnvText, "Environment", &render_text_input(&draft.env_text, cursors[8], input_w, focused == FieldId::EnvText, "KEY=VALUE"));
            push_row(&mut body, FieldId::McpText, "MCP JSON", &render_text_input(&draft.mcp_text, cursors[9], input_w, focused == FieldId::McpText, "{...} or @file.json"));
        }

        // Visual breathing room separating inputs from the primary action button.
        body.push((None, pad_line("")));

        let btn_text = if input_w >= 25 {
            "  Create & Open Session  ".to_owned()
        } else {
            format!(" {} ", truncate_str("Create & Open", input_w.saturating_sub(2).max(1)))
        };
        let btn = if focused == FieldId::Submit {
            format!("{INVERT_ACCENT}{btn_text}{RESET}")
        } else {
            format!("{ACCENT_BG}{BOLD}{FG}{btn_text}{RESET}")
        };
        push_row(&mut body, FieldId::Submit, "", &btn);
        if term_rows >= 28 {
            body.push((None, pad_line("")));
        }

        // Bottom chrome: optional error banner, live launch preview, key hints, bottom border.
        let mut footer_tail = Vec::new();
        if !error.is_empty() {
            footer_tail.push(pad_line(&format!("{RED}{}{RESET}", truncate_str(error, inner))));
            footer_tail.push(format!("{BORDER}├{top_bar}┤{RESET}"));
        }
        let eff_model = effective_provider_model(
            selected_provider.and_then(|p| p.model.as_deref()),
            Some(&draft.model),
        );
        let instr_opt = (!draft.instructions.trim().is_empty()).then_some(draft.instructions.trim());
        let ctx_opt = outpost_protocol::session::parse_opt_context_window(&draft.context_window)
            .ok()
            .flatten();
        let effort_opt =
            outpost_protocol::session::parse_opt_reasoning_effort(&draft.reasoning_effort)
                .ok()
                .flatten();
        let preview = preview_start_command(
            draft.tool,
            instr_opt,
            eff_model,
            ctx_opt,
            effort_opt.as_deref(),
            &draft.args,
            None,
        );
        let mut tags = Vec::new();
        if let Some(p) = selected_provider {
            tags.push(p.name.clone());
        }
        if let Some(px) = selected_proxy {
            tags.push(format!("via {}", px.name));
        }
        if !draft.tool.supports_terminal() {
            tags.push("Outpost Chat".to_owned());
        }
        let preview_line = if tags.is_empty() {
            format!(
                "{ACCENT}${RESET} {DIM}{}{RESET}",
                truncate_str(&preview.command, inner.saturating_sub(2))
            )
        } else {
            let tag_str = format!("  · {}", tags.join(" · "));
            let tag_w = str_display_width(&tag_str);
            let cmd_budget = inner.saturating_sub(2 + tag_w);
            if cmd_budget >= 12 {
                format!(
                    "{ACCENT}${RESET} {DIM}{}{RESET}{MUTED}{tag_str}{RESET}",
                    truncate_str(&preview.command, cmd_budget)
                )
            } else {
                format!(
                    "{ACCENT}${RESET} {DIM}{}{RESET}",
                    truncate_str(&preview.command, inner.saturating_sub(2))
                )
            }
        };
        footer_tail.push(pad_line(&preview_line));

        let footer = if str_display_width(FOOTER_FULL) <= inner {
            FOOTER_FULL.to_owned()
        } else if str_display_width(FOOTER_MED) <= inner {
            FOOTER_MED.to_owned()
        } else {
            truncate_str(FOOTER_SHORT, inner)
        };
        footer_tail.push(pad_line(&format!("{MUTED}{footer}{RESET}")));
        footer_tail.push(format!("{BORDER}╰{top_bar}╯{RESET}"));

        // Assemble final lines, vertically scrolling body cleanly if `term_rows` is very short.
        let fixed_chrome = header_lines.len() + 2 + footer_tail.len(); // 2 = top & bottom body dividers
        let max_body = term_rows.saturating_sub(fixed_chrome).max(1);
        let (win_start, win_end) = if body.len() <= max_body {
            (0usize, body.len())
        } else {
            let focus_start = body
                .iter()
                .position(|(fid, _)| *fid == Some(focused))
                .unwrap_or(0);
            let focus_end = body
                .iter()
                .rposition(|(fid, _)| *fid == Some(focused))
                .map(|p| p + 1)
                .unwrap_or(focus_start + 1);
            let focus_h = focus_end.saturating_sub(focus_start);
            let mut start = if focus_h >= max_body {
                focus_start
            } else {
                let ideal = focus_start.saturating_sub((max_body - focus_h) / 2);
                ideal.min(body.len() - max_body)
            };
            let mut end = (start + max_body).min(body.len());
            if focus_end > end {
                end = focus_end.min(body.len());
                start = end.saturating_sub(max_body);
            }
            (start, end)
        };

        let top_hint = (win_start > 0).then_some("↑ more");
        let bot_hint = (win_end < body.len()).then_some("↓ more");

        let mut lines = Vec::with_capacity(fixed_chrome + (win_end - win_start));
        lines.extend(header_lines);
        lines.push(divider_with_hint(bar_w, top_hint));
        for (_, line) in &body[win_start..win_end] {
            lines.push(line.clone());
        }
        lines.push(divider_with_hint(bar_w, bot_hint));
        lines.extend(footer_tail);

        let left_pad = term_cols.saturating_sub(box_cols) / 2;
        let top_pad = (term_rows.saturating_sub(lines.len()) * 2) / 5;
        RenderedFrame {
            box_cols,
            left_pad,
            top_pad,
            lines,
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Key {
        Char(char),
        Paste(String),
        Up,
        Down,
        Left,
        Right,
        Home,
        End,
        Tab,
        BackTab,
        Enter,
        Backspace,
        Delete,
        Escape,
        CtrlC,
        CtrlS,
        CtrlA,
        CtrlE,
        CtrlU,
        CtrlK,
        CtrlW,
    }

    /// Stateful key decoder that handles split UTF-8 byte sequences, multi-chunk bracketed pastes,
    /// Alt-key chords (without falsely closing on Escape), and unknown CSI sequences safely.
    #[derive(Default)]
    pub struct InputParser {
        pending_utf8: Vec<u8>,
        in_paste: bool,
        paste_buf: String,
    }

    impl InputParser {
        pub fn feed(&mut self, bytes: &[u8]) -> Vec<Key> {
            self.pending_utf8.extend_from_slice(bytes);
            let mut text = String::new();
            loop {
                match std::str::from_utf8(&self.pending_utf8) {
                    Ok(valid) => {
                        text.push_str(valid);
                        self.pending_utf8.clear();
                        break;
                    }
                    Err(e) => {
                        let valid_len = e.valid_up_to();
                        if valid_len > 0 {
                            text.push_str(std::str::from_utf8(&self.pending_utf8[..valid_len]).unwrap());
                        }
                        if let Some(err_len) = e.error_len() {
                            text.push('\u{FFFD}');
                            self.pending_utf8.drain(..valid_len + err_len);
                        } else {
                            // Incomplete trailing UTF-8 sequence — wait for next read().
                            self.pending_utf8.drain(..valid_len);
                            break;
                        }
                    }
                }
            }
            self.parse_str(&text)
        }

        fn parse_str(&mut self, chunk: &str) -> Vec<Key> {
            let mut keys = Vec::new();
            let mut i = 0usize;
            while i < chunk.len() {
                let rest = &chunk[i..];
                if self.in_paste {
                    if let Some(end) = rest.find("\x1b[201~") {
                        self.paste_buf.push_str(&rest[..end]);
                        self.in_paste = false;
                        keys.push(Key::Paste(std::mem::take(&mut self.paste_buf)));
                        i += end + 6;
                    } else {
                        self.paste_buf.push_str(rest);
                        break;
                    }
                    continue;
                }
                if rest.starts_with("\x1b[200~") {
                    self.in_paste = true;
                    self.paste_buf.clear();
                    i += 6;
                    continue;
                }
                if rest.starts_with("\x1b[A") || rest.starts_with("\x1bOA") {
                    keys.push(Key::Up);
                    i += 3;
                    continue;
                }
                if rest.starts_with("\x1b[B") || rest.starts_with("\x1bOB") {
                    keys.push(Key::Down);
                    i += 3;
                    continue;
                }
                if rest.starts_with("\x1b[C") || rest.starts_with("\x1bOC") {
                    keys.push(Key::Right);
                    i += 3;
                    continue;
                }
                if rest.starts_with("\x1b[D") || rest.starts_with("\x1bOD") {
                    keys.push(Key::Left);
                    i += 3;
                    continue;
                }
                if rest.starts_with("\x1b[Z") {
                    keys.push(Key::BackTab);
                    i += 3;
                    continue;
                }
                if rest.starts_with("\x1b[H") || rest.starts_with("\x1bOH") {
                    keys.push(Key::Home);
                    i += 3;
                    continue;
                }
                if rest.starts_with("\x1b[1~") || rest.starts_with("\x1b[7~") {
                    keys.push(Key::Home);
                    i += 4;
                    continue;
                }
                if rest.starts_with("\x1b[F") || rest.starts_with("\x1bOF") {
                    keys.push(Key::End);
                    i += 3;
                    continue;
                }
                if rest.starts_with("\x1b[4~") || rest.starts_with("\x1b[8~") {
                    keys.push(Key::End);
                    i += 4;
                    continue;
                }
                if rest.starts_with("\x1b[3~") {
                    keys.push(Key::Delete);
                    i += 4;
                    continue;
                }
                if let Some(csi_body) = rest.strip_prefix("\x1b[") {
                    // Safely consume any unrecognized CSI sequence without landing mid-codepoint.
                    let mut consumed = 2usize;
                    let mut finished = false;
                    for (off, ch) in csi_body.char_indices() {
                        consumed = 2 + off + ch.len_utf8();
                        if ('@'..='~').contains(&ch) {
                            finished = true;
                            break;
                        }
                        if !(' '..='?').contains(&ch) {
                            break;
                        }
                    }
                    if finished {
                        i += consumed;
                        continue;
                    }
                }
                if let Some(after_esc) = rest.strip_prefix('\x1b')
                    && let Some(next_ch) = after_esc.chars().next()
                    && next_ch != '\x1b'
                {
                    // Alt-key chord (e.g. Alt+Backspace -> delete word); do not treat as Escape cancel.
                    if matches!(next_ch, '\x7f' | '\x08') {
                        keys.push(Key::CtrlW);
                    }
                    i += 1 + next_ch.len_utf8();
                    continue;
                }
                let ch = rest.chars().next().unwrap();
                let len = ch.len_utf8();
                match ch {
                    '\x1b' => keys.push(Key::Escape),
                    '\x03' => keys.push(Key::CtrlC),
                    '\x13' => keys.push(Key::CtrlS),
                    '\x01' => keys.push(Key::CtrlA),
                    '\x05' => keys.push(Key::CtrlE),
                    '\x15' => keys.push(Key::CtrlU),
                    '\x0b' => keys.push(Key::CtrlK),
                    '\x17' => keys.push(Key::CtrlW),
                    '\t' => keys.push(Key::Tab),
                    '\r' | '\n' => keys.push(Key::Enter),
                    '\x7f' | '\x08' => keys.push(Key::Backspace),
                    c if c >= ' ' => keys.push(Key::Char(c)),
                    _ => {}
                }
                i += len;
            }
            keys
        }
    }
}

#[cfg(unix)]
mod unix_impl {
    use super::*;

    static RESIZED: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_sigwinch(_sig: libc::c_int) {
        RESIZED.store(true, Ordering::Relaxed);
    }

    pub fn take_resized() -> bool {
        RESIZED.swap(false, Ordering::AcqRel)
    }

    pub struct TuiTerminalGuard {
        saved: libc::termios,
        prev_winch: libc::sighandler_t,
    }

    impl TuiTerminalGuard {
        pub fn enter() -> Option<Self> {
            unsafe {
                let mut saved: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(libc::STDIN_FILENO, &mut saved) != 0 {
                    return None;
                }
                let mut raw = saved;
                libc::cfmakeraw(&mut raw);
                if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
                    return None;
                }
                RESIZED.store(false, Ordering::Relaxed);
                let prev_winch = libc::signal(
                    libc::SIGWINCH,
                    handle_sigwinch as *const () as libc::sighandler_t,
                );
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(b"\x1b[?1049h\x1b[?25l\x1b[?2004h");
                let _ = out.flush();
                Some(Self { saved, prev_winch })
            }
        }
    }

    impl Drop for TuiTerminalGuard {
        fn drop(&mut self) {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(b"\x1b[?2004l\x1b[?25h\x1b[?1049l");
            let _ = out.flush();
            unsafe {
                libc::signal(libc::SIGWINCH, self.prev_winch);
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.saved);
            }
        }
    }

    /// Wait for either stdin readability or a `SIGWINCH` resize signal.
    pub fn wait_input_or_resize() -> bool {
        loop {
            if take_resized() {
                return false;
            }
            let mut pfd = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 200) };
            if rc > 0 {
                return true;
            }
            if take_resized() {
                return false;
            }
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return true;
            }
        }
    }

    pub fn tty_size() -> (usize, usize) {
        unsafe {
            let mut ws: libc::winsize = std::mem::zeroed();
            if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
                && ws.ws_col > 0
                && ws.ws_row > 0
            {
                return (usize::from(ws.ws_col), usize::from(ws.ws_row));
            }
        }
        (80, 24)
    }

    pub fn field_str_mut(draft: &mut NewSessionDraft, f: FieldId) -> Option<&mut String> {
        match f {
            FieldId::Name => Some(&mut draft.name),
            FieldId::RootDir => Some(&mut draft.root_dir),
            FieldId::Instructions => Some(&mut draft.instructions),
            FieldId::Model => Some(&mut draft.model),
            FieldId::ContextWindow => Some(&mut draft.context_window),
            FieldId::ReasoningEffort => Some(&mut draft.reasoning_effort),
            FieldId::Mode => Some(&mut draft.mode),
            FieldId::Args => Some(&mut draft.args),
            FieldId::EnvText => Some(&mut draft.env_text),
            FieldId::McpText => Some(&mut draft.mcp_text),
            _ => None,
        }
    }

    pub fn char_to_byte(s: &str, char_idx: usize) -> usize {
        s.char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(s.len())
    }
}

#[cfg(unix)]
use layout::{
    compatible_providers, dir_exists, render_frame, resolve_dir, show_create_dir_row, InputParser,
    Key,
};
#[cfg(unix)]
use unix_impl::*;

/// Run the interactive `outpost new` form in the alternate screen buffer.
pub fn run_new_session_tui(opts: TuiOptions<'_>) -> MachineResult<Option<NewSessionDraft>> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(MachineError::bad_request(
            "Interactive mode requires a TTY. Pass --yes to create non-interactively.",
        ));
    }

    #[cfg(not(unix))]
    {
        let _ = opts;
        Err(MachineError::bad_request(
            "Interactive TUI is currently Unix-only. Pass --yes on Windows.",
        ))
    }

    #[cfg(unix)]
    {
        let _guard = TuiTerminalGuard::enter().ok_or_else(|| {
            MachineError::internal("Could not enter raw terminal mode for interactive TUI.")
        })?;

        let mut draft = opts.initial.clone();
        let mut name_touched = false;
        let mut create_dir_touched = false;
        let mut advanced_open = !draft.model.trim().is_empty()
            || !draft.context_window.trim().is_empty()
            || !draft.reasoning_effort.trim().is_empty()
            || !draft.mode.trim().is_empty()
            || !draft.args.trim().is_empty()
            || !draft.env_text.trim().is_empty()
            || !draft.mcp_text.trim().is_empty();
        let mut error = String::new();
        let mut focused = FieldId::Name;

        let mut cursors: [usize; 10] = [
            draft.name.chars().count(),
            draft.root_dir.chars().count(),
            draft.instructions.chars().count(),
            draft.model.chars().count(),
            draft.context_window.chars().count(),
            draft.reasoning_effort.chars().count(),
            draft.mode.chars().count(),
            draft.args.chars().count(),
            draft.env_text.chars().count(),
            draft.mcp_text.chars().count(),
        ];
        let cursor_slot = |f: FieldId| -> Option<usize> {
            match f {
                FieldId::Name => Some(0),
                FieldId::RootDir => Some(1),
                FieldId::Instructions => Some(2),
                FieldId::Model => Some(3),
                FieldId::ContextWindow => Some(4),
                FieldId::ReasoningEffort => Some(5),
                FieldId::Mode => Some(6),
                FieldId::Args => Some(7),
                FieldId::EnvText => Some(8),
                FieldId::McpText => Some(9),
                _ => None,
            }
        };

        let visible_fields = |draft: &NewSessionDraft, advanced: bool| -> Vec<FieldId> {
            let mut list = vec![FieldId::Name, FieldId::Tool, FieldId::RootDir];
            if show_create_dir_row(draft, opts.initial_cwd) {
                list.push(FieldId::CreateDirectory);
            }
            if !opts.providers.is_empty() {
                list.push(FieldId::Provider);
            }
            if !opts.proxies.is_empty() {
                list.push(FieldId::Proxy);
            }
            if !opts.existing_sessions.is_empty() {
                list.push(FieldId::CopyFrom);
            }
            list.push(FieldId::Instructions);
            list.push(FieldId::Advanced);
            if advanced {
                list.extend([
                    FieldId::Model,
                    FieldId::ContextWindow,
                    FieldId::ReasoningEffort,
                    FieldId::Mode,
                    FieldId::Args,
                    FieldId::EnvText,
                    FieldId::McpText,
                ]);
            }
            list.push(FieldId::Submit);
            list
        };

        let cycle_selector = |focused: FieldId,
                              right: bool,
                              draft: &mut NewSessionDraft,
                              create_dir_touched: &mut bool,
                              advanced_open: &mut bool,
                              cursors: &mut [usize; 10]| {
            match focused {
                FieldId::Tool if !opts.installed_tools.is_empty() => {
                    let pos = opts
                        .installed_tools
                        .iter()
                        .position(|&t| t == draft.tool)
                        .unwrap_or(0);
                    let next = if right {
                        (pos + 1) % opts.installed_tools.len()
                    } else {
                        (pos + opts.installed_tools.len() - 1) % opts.installed_tools.len()
                    };
                    draft.tool = opts.installed_tools[next];
                    if let Some(ref pid) = draft.provider_id {
                        let still_compat = opts
                            .providers
                            .iter()
                            .find(|p| p.id == *pid)
                            .is_some_and(|p| provider_supports_tool(p.api, draft.tool));
                        if !still_compat {
                            draft.provider_id = None;
                        }
                    }
                }
                FieldId::CreateDirectory => {
                    draft.create_directory = !draft.create_directory;
                    *create_dir_touched = true;
                }
                FieldId::Provider if !opts.providers.is_empty() => {
                    let compat = compatible_providers(opts.providers, draft.tool);
                    if !compat.is_empty() {
                        let total = compat.len() + 1;
                        let cur_idx = draft
                            .provider_id
                            .as_deref()
                            .and_then(|id| compat.iter().position(|p| p.id == id))
                            .map(|p| p + 1)
                            .unwrap_or(0);
                        let next = if right {
                            (cur_idx + 1) % total
                        } else {
                            (cur_idx + total - 1) % total
                        };
                        draft.provider_id = if next == 0 {
                            None
                        } else {
                            Some(compat[next - 1].id.clone())
                        };
                    }
                }
                FieldId::Proxy if !opts.proxies.is_empty() => {
                    let total = opts.proxies.len() + 1;
                    let cur_idx = draft
                        .proxy_id
                        .as_deref()
                        .and_then(|id| opts.proxies.iter().position(|p| p.id == id))
                        .map(|p| p + 1)
                        .unwrap_or(0);
                    let next = if right {
                        (cur_idx + 1) % total
                    } else {
                        (cur_idx + total - 1) % total
                    };
                    draft.proxy_id = if next == 0 {
                        None
                    } else {
                        Some(opts.proxies[next - 1].id.clone())
                    };
                }
                FieldId::CopyFrom if !opts.existing_sessions.is_empty() => {
                    let total = opts.existing_sessions.len() + 1;
                    let cur_idx = draft
                        .copy_from_id
                        .as_deref()
                        .and_then(|id| opts.existing_sessions.iter().position(|s| s.id == id))
                        .map(|p| p + 1)
                        .unwrap_or(0);
                    let next = if right {
                        (cur_idx + 1) % total
                    } else {
                        (cur_idx + total - 1) % total
                    };
                    if next == 0 {
                        draft.copy_from_id = None;
                        draft.provider_id = None;
                        draft.proxy_id = None;
                        draft.instructions.clear();
                        draft.model.clear();
                        draft.context_window.clear();
                        draft.reasoning_effort.clear();
                        draft.mode.clear();
                        draft.args.clear();
                        draft.env_text.clear();
                        draft.mcp_text.clear();
                    } else {
                        let src = &opts.existing_sessions[next - 1];
                        draft.copy_from_id = Some(src.id.clone());
                        if opts.installed_tools.contains(&src.tool) {
                            draft.tool = src.tool;
                        }
                        draft.provider_id = src
                            .config
                            .launch
                            .provider
                            .as_deref()
                            .and_then(|pid| opts.providers.iter().find(|p| p.id == pid))
                            .filter(|p| provider_supports_tool(p.api, draft.tool))
                            .map(|p| p.id.clone());
                        draft.proxy_id = src
                            .config
                            .launch
                            .proxy
                            .as_deref()
                            .and_then(|pid| opts.proxies.iter().find(|p| p.id == pid))
                            .map(|p| p.id.clone());
                        draft.instructions = src.config.launch.instructions.clone().unwrap_or_default();
                        draft.model = src.config.launch.model.clone().unwrap_or_default();
                        draft.context_window = src
                            .config
                            .launch
                            .context_window
                            .map(outpost_protocol::session::format_context_window)
                            .unwrap_or_default();
                        draft.reasoning_effort = src
                            .config
                            .launch
                            .reasoning_effort
                            .clone()
                            .unwrap_or_default();
                        draft.mode = src.config.launch.mode.clone().unwrap_or_default();
                        draft.args = src.config.launch.args.clone();
                        draft.env_text = (opts.format_env)(&src.config.launch.env);
                        draft.mcp_text = if src.config.launch.mcp_servers.is_empty() {
                            String::new()
                        } else {
                            serde_json::to_string(&src.config.launch.mcp_servers).unwrap_or_default()
                        };
                        if !draft.model.is_empty()
                            || !draft.context_window.is_empty()
                            || !draft.reasoning_effort.is_empty()
                            || !draft.mode.is_empty()
                            || !draft.args.is_empty()
                            || !draft.env_text.is_empty()
                            || !draft.mcp_text.is_empty()
                        {
                            *advanced_open = true;
                        }
                    }
                    cursors[2] = draft.instructions.chars().count();
                    cursors[3] = draft.model.chars().count();
                    cursors[4] = draft.context_window.chars().count();
                    cursors[5] = draft.reasoning_effort.chars().count();
                    cursors[6] = draft.mode.chars().count();
                    cursors[7] = draft.args.chars().count();
                    cursors[8] = draft.env_text.chars().count();
                    cursors[9] = draft.mcp_text.chars().count();
                }
                FieldId::Advanced => *advanced_open = !*advanced_open,
                _ => {}
            }
        };

        let render = |draft: &NewSessionDraft,
                      focused: FieldId,
                      advanced_open: bool,
                      cursors: &[usize; 10],
                      error: &str| {
            let (term_cols, term_rows) = tty_size();
            let frame = render_frame(
                &opts,
                draft,
                focused,
                advanced_open,
                cursors,
                error,
                (term_cols, term_rows),
            );
            // Synchronized cursor-positioned redraw avoids full-screen `\x1b[2J` flicker.
            let mut out_buf = String::with_capacity(term_rows * (frame.box_cols + 32));
            out_buf.push_str("\x1b[?2026h");
            let margin = " ".repeat(frame.left_pad);
            for r in 0..term_rows {
                use std::fmt::Write as _;
                let _ = write!(out_buf, "\x1b[{};1H", r + 1);
                if r >= frame.top_pad && r - frame.top_pad < frame.lines.len() {
                    out_buf.push_str(&margin);
                    out_buf.push_str(&frame.lines[r - frame.top_pad]);
                }
                out_buf.push_str("\x1b[K");
            }
            out_buf.push_str("\x1b[?2026l");
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(out_buf.as_bytes());
            let _ = out.flush();
        };

        render(&draft, focused, advanced_open, &cursors, &error);

        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 4096];
        let mut parser = InputParser::default();
        loop {
            if !wait_input_or_resize() {
                render(&draft, focused, advanced_open, &cursors, &error);
                continue;
            }
            let n = match stdin.read(&mut buf) {
                Ok(0) | Err(_) => return Ok(None),
                Ok(n) => n,
            };
            for key in parser.feed(&buf[..n]) {
                error.clear();
                let fields = visible_fields(&draft, advanced_open);
                let idx = fields.iter().position(|&f| f == focused).unwrap_or(0);
                match key {
                    Key::CtrlC | Key::Escape => return Ok(None),
                    Key::CtrlS => {
                        if let Some((bad_field, msg)) = (opts.validate)(&draft) {
                            error = msg;
                            if let Some(bf) = bad_field {
                                if matches!(bf, FieldId::Model | FieldId::ContextWindow | FieldId::ReasoningEffort | FieldId::Mode | FieldId::Args | FieldId::EnvText | FieldId::McpText) {
                                    advanced_open = true;
                                }
                                focused = bf;
                            }
                        } else {
                            return Ok(Some(draft));
                        }
                    }
                    Key::Tab | Key::Down => {
                        focused = fields[(idx + 1) % fields.len()];
                    }
                    Key::BackTab | Key::Up => {
                        focused = fields[(idx + fields.len() - 1) % fields.len()];
                    }
                    Key::Enter => match focused {
                        FieldId::Advanced => advanced_open = !advanced_open,
                        FieldId::CreateDirectory => {
                            draft.create_directory = !draft.create_directory;
                            create_dir_touched = true;
                        }
                        FieldId::Submit => {
                            if let Some((bad_field, msg)) = (opts.validate)(&draft) {
                                error = msg;
                                if let Some(bf) = bad_field {
                                    if matches!(bf, FieldId::Model | FieldId::ContextWindow | FieldId::ReasoningEffort | FieldId::Mode | FieldId::Args | FieldId::EnvText | FieldId::McpText) {
                                        advanced_open = true;
                                    }
                                    focused = bf;
                                }
                            } else {
                                return Ok(Some(draft));
                            }
                        }
                        _ => {
                            focused = fields[(idx + 1) % fields.len()];
                        }
                    },
                    Key::Left | Key::Right if !focused.is_text() => {
                        cycle_selector(
                            focused,
                            matches!(key, Key::Right),
                            &mut draft,
                            &mut create_dir_touched,
                            &mut advanced_open,
                            &mut cursors,
                        );
                    }
                    Key::Char(' ') if !focused.is_text() => {
                        if focused == FieldId::Submit {
                            if let Some((bad_field, msg)) = (opts.validate)(&draft) {
                                error = msg;
                                if let Some(bf) = bad_field {
                                    if matches!(bf, FieldId::Model | FieldId::ContextWindow | FieldId::ReasoningEffort | FieldId::Mode | FieldId::Args | FieldId::EnvText | FieldId::McpText) {
                                        advanced_open = true;
                                    }
                                    focused = bf;
                                }
                            } else {
                                return Ok(Some(draft));
                            }
                        } else {
                            cycle_selector(
                                focused,
                                true,
                                &mut draft,
                                &mut create_dir_touched,
                                &mut advanced_open,
                                &mut cursors,
                            );
                        }
                    }
                    other => {
                        if let Some(slot) = cursor_slot(focused)
                            && let Some(text) = field_str_mut(&mut draft, focused)
                        {
                            let mut cur = cursors[slot].min(text.chars().count());
                            let mut modified = false;
                            match other {
                                Key::Left => cur = cur.saturating_sub(1),
                                Key::Right => cur = (cur + 1).min(text.chars().count()),
                                Key::Home | Key::CtrlA => cur = 0,
                                Key::End | Key::CtrlE => cur = text.chars().count(),
                                Key::CtrlU => {
                                    let b = char_to_byte(text, cur);
                                    text.drain(..b);
                                    cur = 0;
                                    modified = true;
                                }
                                Key::CtrlK => {
                                    let b = char_to_byte(text, cur);
                                    text.truncate(b);
                                    modified = true;
                                }
                                Key::CtrlW => {
                                    let chars: Vec<char> = text.chars().collect();
                                    let mut start = cur;
                                    while start > 0 && chars[start - 1].is_whitespace() {
                                        start -= 1;
                                    }
                                    while start > 0 && !chars[start - 1].is_whitespace() {
                                        start -= 1;
                                    }
                                    let b0 = char_to_byte(text, start);
                                    let b1 = char_to_byte(text, cur);
                                    text.replace_range(b0..b1, "");
                                    cur = start;
                                    modified = true;
                                }
                                Key::Backspace => {
                                    if cur > 0 {
                                        let b0 = char_to_byte(text, cur - 1);
                                        let b1 = char_to_byte(text, cur);
                                        text.replace_range(b0..b1, "");
                                        cur -= 1;
                                        modified = true;
                                    }
                                }
                                Key::Delete => {
                                    if cur < text.chars().count() {
                                        let b0 = char_to_byte(text, cur);
                                        let b1 = char_to_byte(text, cur + 1);
                                        text.replace_range(b0..b1, "");
                                        modified = true;
                                    }
                                }
                                Key::Char(c) => {
                                    let b = char_to_byte(text, cur);
                                    text.insert(b, c);
                                    cur += 1;
                                    modified = true;
                                }
                                Key::Paste(s) => {
                                    let clean: String = s.chars().filter(|&c| c >= ' ').collect();
                                    let b = char_to_byte(text, cur);
                                    text.insert_str(b, &clean);
                                    cur += clean.chars().count();
                                    modified = true;
                                }
                                _ => {}
                            }
                            cursors[slot] = cur;
                            if modified {
                                if focused == FieldId::Name {
                                    name_touched = true;
                                } else if focused == FieldId::RootDir {
                                    let exists = dir_exists(&draft.root_dir, opts.initial_cwd);
                                    if !create_dir_touched {
                                        draft.create_directory = !exists;
                                    }
                                    if !name_touched
                                        && let Some(resolved) = resolve_dir(&draft.root_dir, opts.initial_cwd)
                                    {
                                        let next = (opts.default_name_for_dir)(&resolved);
                                        if !next.is_empty() {
                                            draft.name = next;
                                            cursors[0] = draft.name.chars().count();
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            render(&draft, focused, advanced_open, &cursors, &error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::layout::*;
    use super::*;
    use outpost_protocol::provider::ProviderApi;
    use outpost_protocol::session::{DeliveryMode, LaunchSettings, SessionConfig};

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                continue;
            }
            out.push(ch);
        }
        out
    }

    fn sample_draft() -> NewSessionDraft {
        NewSessionDraft {
            name: "outpost-2".into(),
            tool: HarnessId::Claude,
            root_dir: "/root/outpost".into(),
            create_directory: false,
            provider_id: None,
            proxy_id: None,
            instructions: String::new(),
            model: String::new(),
            context_window: String::new(),
            reasoning_effort: String::new(),
            mode: String::new(),
            args: String::new(),
            env_text: String::new(),
            mcp_text: String::new(),
            copy_from_id: None,
        }
    }

    fn sample_providers() -> Vec<ProviderView> {
        vec![
            ProviderView {
                id: "11111111111111111111111111111111".into(),
                name: "Company Gateway (Anthropic)".into(),
                api: ProviderApi::Anthropic,
                base_url: "https://gw.example.com/anthropic".into(),
                model: None,
                skip_tls_verify: false,
                has_api_key: true,
            },
            ProviderView {
                id: "22222222222222222222222222222222".into(),
                name: "KimiCode-k3.1".into(),
                api: ProviderApi::OpenAiCompletions,
                base_url: "https://gw.example.com/v1".into(),
                model: Some("Kimi-K3.1-Pro".into()),
                skip_tls_verify: false,
                has_api_key: true,
            },
        ]
    }

    fn sample_proxies() -> Vec<ProxyView> {
        vec![ProxyView {
            id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            name: "corp-proxy".into(),
            kind: ProxyType::Http,
            host: "proxy.example.com".into(),
            port: 443,
            username: Some("ke".into()),
            has_password: true,
            tls: true,
            skip_tls_verify: false,
            no_proxy: vec!["localhost".into()],
        }]
    }

    fn sample_existing() -> StoredSession {
        StoredSession {
            id: "sess-1".into(),
            name: "existing-app".into(),
            tool: HarnessId::Codex,
            root_dir: "/root/existing-app".into(),
            created_at: "2026-12-12T00:00:00Z".into(),
            last_connected_at: None,
            storage: BTreeMap::new(),
            delivery: DeliveryMode::Auto,
            config: SessionConfig {
                revision: 1,
                launch: LaunchSettings::default(),
            },
            conversation: None,
            conversations: Vec::new(),
        }
    }

    #[test]
    fn frame_never_exceeds_box_width_across_sizes_and_states() {
        let cwd = Path::new("/root/outpost");
        let existing = vec![sample_existing()];
        let providers = sample_providers();
        let proxies = sample_proxies();
        let default_name = |_: &Path| "demo".to_owned();
        let validate = |_: &NewSessionDraft| None;
        let format_env = |_: &BTreeMap<String, String>| String::new();

        for (term_cols, term_rows) in [
            (44usize, 32usize),
            (52, 32),
            (60, 32),
            (64, 32),
            (72, 32),
            (80, 32),
            (96, 36),
            (120, 40),
            (160, 44),
        ] {
            let expected_cols = compute_box_cols(term_cols);
            for focused in [
                FieldId::Name,
                FieldId::Tool,
                FieldId::RootDir,
                FieldId::Provider,
                FieldId::Proxy,
                FieldId::CopyFrom,
                FieldId::Advanced,
                FieldId::Submit,
            ] {
                for &tool in &HarnessId::ALL {
                    let mut draft = sample_draft();
                    draft.tool = tool;
                    draft.provider_id = compatible_providers(&providers, tool)
                        .first()
                        .map(|p| p.id.clone());
                    draft.proxy_id = Some(proxies[0].id.clone());
                    let opts = TuiOptions {
                        initial: draft.clone(),
                        initial_cwd: cwd,
                        installed_tools: &HarnessId::ALL,
                        missing_tools: &[HarnessId::Deepseek, HarnessId::Antigravity],
                        existing_sessions: &existing,
                        providers: &providers,
                        proxies: &proxies,
                        default_name_for_dir: &default_name,
                        validate: &validate,
                        format_env: &format_env,
                    };
                    let cursors = [9, 13, 0, 0, 0, 0, 0, 0, 0, 0];
                    for advanced in [false, true] {
                        let frame = render_frame(
                            &opts,
                            &draft,
                            focused,
                            advanced,
                            &cursors,
                            "A validation error that might be fairly long on narrow terminals",
                            (term_cols, term_rows),
                        );
                        assert_eq!(frame.box_cols, expected_cols);
                        assert!(frame.left_pad + frame.box_cols <= term_cols);
                        assert!(frame.top_pad + frame.lines.len() <= term_rows);
                        for (idx, line) in frame.lines.iter().enumerate() {
                            assert_eq!(
                                visible_width(line),
                                expected_cols,
                                "line {idx} width mismatch at {term_cols}x{term_rows}, focused={focused:?}, tool={tool:?}, advanced={advanced}: {:?}",
                                strip_ansi(line),
                            );
                        }
                        let plain_all = frame
                            .lines
                            .iter()
                            .map(|l| strip_ansi(l))
                            .collect::<Vec<_>>()
                            .join("\n");
                        for h in HarnessId::ALL {
                            if expected_cols >= 52 {
                                assert!(
                                    plain_all.contains(h.label()),
                                    "missing tool label {:?} at {term_cols}x{term_rows}",
                                    h.label()
                                );
                            }
                        }
                        assert!(plain_all.contains("$ "), "missing live command preview at {term_cols}x{term_rows}");
                    }
                }
            }
        }
    }

    #[test]
    fn centers_dialog_on_large_terminals_and_scrolls_cleanly_on_short_terminals() {
        let cwd = Path::new("/root/outpost");
        let existing = vec![sample_existing()];
        let providers = sample_providers();
        let proxies = sample_proxies();
        let default_name = |_: &Path| "demo".to_owned();
        let validate = |_: &NewSessionDraft| None;
        let format_env = |_: &BTreeMap<String, String>| String::new();
        let draft = sample_draft();
        let opts = TuiOptions {
            initial: draft.clone(),
            initial_cwd: cwd,
            installed_tools: &HarnessId::ALL,
            missing_tools: &[],
            existing_sessions: &existing,
            providers: &providers,
            proxies: &proxies,
            default_name_for_dir: &default_name,
            validate: &validate,
            format_env: &format_env,
        };
        let cursors = [9, 13, 0, 0, 0, 0, 0, 0, 0, 0];

        // Large terminal (140x40): centered horizontally and optically vertically.
        let large = render_frame(&opts, &draft, FieldId::Tool, false, &cursors, "", (140, 40));
        assert_eq!(large.box_cols, 108);
        assert_eq!(large.left_pad, 16);
        assert!(large.top_pad >= 6 && large.top_pad <= 12, "top_pad={}", large.top_pad);

        // Short terminal (80x16) with Advanced expanded: never overflows vertically and keeps focus visible.
        for (focused, expected_label) in [
            (FieldId::Name, "Name"),
            (FieldId::Model, "Model"),
            (FieldId::McpText, "MCP JSON"),
            (FieldId::Submit, "Create & Open Session"),
        ] {
            let short = render_frame(&opts, &draft, focused, true, &cursors, "", (80, 16));
            assert!(
                short.lines.len() <= 16,
                "short terminal overflowed: {} > 16",
                short.lines.len()
            );
            assert_eq!(short.top_pad, 0);
            for line in &short.lines {
                assert_eq!(visible_width(line), short.box_cols);
            }
            let plain = short
                .lines
                .iter()
                .map(|l| strip_ansi(l))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                plain.contains(expected_label),
                "focused field {focused:?} ({expected_label}) scrolled out of view:\n{plain}"
            );
        }
    }

    #[test]
    fn input_parser_handles_split_utf8_multi_chunk_paste_and_alt_keys() {
        let mut p = InputParser::default();
        // Split 3-byte Chinese char '中' across two read() chunks
        let zh = "中".as_bytes();
        assert!(p.feed(&zh[..2]).is_empty());
        assert_eq!(p.feed(&zh[2..]), vec![Key::Char('中')]);

        // Multi-chunk bracketed paste containing newlines must emit a single Paste, never Enter
        assert!(p.feed(b"\x1b[200~hello\n").is_empty());
        assert_eq!(
            p.feed(b"world\x1b[201~"),
            vec![Key::Paste("hello\nworld".into())]
        );

        // Alt+Backspace -> CtrlW, unknown Alt+x -> ignored (NOT Escape), standalone ESC -> Escape
        assert_eq!(p.feed(b"\x1b\x7f"), vec![Key::CtrlW]);
        assert_eq!(p.feed(b"\x1bx"), Vec::<Key>::new());
        assert_eq!(p.feed(b"\x1b"), vec![Key::Escape]);

        // Malformed CSI with non-ASCII UTF-8 must not panic
        let _ = p.feed("\x1b[1;中a".as_bytes());
    }

    #[test]
    fn create_dir_row_hides_for_existing_dir_and_shows_for_missing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let existing_dir = tmp.path().to_string_lossy().into_owned();
        let missing_dir = tmp.path().join("does-not-exist").to_string_lossy().into_owned();
        let default_name = |_: &Path| "demo".to_owned();
        let validate = |_: &NewSessionDraft| None;
        let format_env = |_: &BTreeMap<String, String>| String::new();

        let mut draft = sample_draft();
        draft.root_dir = existing_dir;
        draft.create_directory = false;
        let opts = TuiOptions {
            initial: draft.clone(),
            initial_cwd: tmp.path(),
            installed_tools: &HarnessId::ALL,
            missing_tools: &[],
            existing_sessions: &[],
            providers: &[],
            proxies: &[],
            default_name_for_dir: &default_name,
            validate: &validate,
            format_env: &format_env,
        };
        let cursors = [0; 10];
        let text_existing = render_frame(&opts, &draft, FieldId::Name, false, &cursors, "", (80, 26))
            .lines
            .into_iter()
            .map(|l| strip_ansi(&l))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text_existing.contains("Create dir"));

        draft.root_dir = missing_dir;
        draft.create_directory = true;
        let text_missing = render_frame(&opts, &draft, FieldId::Name, false, &cursors, "", (80, 26))
            .lines
            .into_iter()
            .map(|l| strip_ansi(&l))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text_missing.contains("Create dir"));
        assert!(text_missing.contains("[x]"));
    }

    #[test]
    fn tool_pill_wrapping_is_stable_across_selection_changes() {
        for width in [31usize, 43, 59, 75] {
            let baseline: Vec<String> = wrap_tool_pills(&HarnessId::ALL, HarnessId::Claude, true, width)
                .into_iter()
                .map(|r| strip_ansi(&r))
                .collect();
            for &selected in &HarnessId::ALL {
                for focused in [false, true] {
                    let rows = wrap_tool_pills(&HarnessId::ALL, selected, focused, width);
                    for row in &rows {
                        assert!(
                            visible_width(row) <= width,
                            "tool row exceeded max_width={width}: {:?}",
                            strip_ansi(row)
                        );
                    }
                    let stripped: Vec<String> = rows.into_iter().map(|r| strip_ansi(&r)).collect();
                    assert_eq!(
                        stripped, baseline,
                        "selection change to {selected:?} (focused={focused}) shifted pill layout at width={width}"
                    );
                }
            }
        }
    }

    #[test]
    fn wide_cjk_input_respects_box_width() {
        let cwd = Path::new("/root/项目目录");
        let mut draft = sample_draft();
        draft.name = "中文测试会话名称一二三四五六七八九十".into();
        draft.root_dir = "/root/我的项目/子目录/测试路径".into();
        let default_name = |_: &Path| "demo".to_owned();
        let validate = |_: &NewSessionDraft| None;
        let format_env = |_: &BTreeMap<String, String>| String::new();
        let opts = TuiOptions {
            initial: draft.clone(),
            initial_cwd: cwd,
            installed_tools: &HarnessId::ALL,
            missing_tools: &[],
            existing_sessions: &[],
            providers: &[],
            proxies: &[],
            default_name_for_dir: &default_name,
            validate: &validate,
            format_env: &format_env,
        };
        let cursors = [draft.name.chars().count(), draft.root_dir.chars().count(), 0, 0, 0, 0, 0, 0, 0, 0];
        let frame = render_frame(&opts, &draft, FieldId::Name, false, &cursors, "", (64, 26));
        for (idx, line) in frame.lines.iter().enumerate() {
            assert_eq!(visible_width(line), frame.box_cols, "CJK line {idx} overflowed: {:?}", strip_ansi(line));
        }
    }
}

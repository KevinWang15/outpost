//! Zero-dependency raw-mode ANSI interactive TUI for `outpost new`.
//!
//! Runs inside the alternate screen buffer and always restores terminal mode on drop.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::state::expand_home_path;
use outpost_protocol::harness::HarnessId;
use std::collections::BTreeMap;
use std::io::IsTerminal;
#[cfg(unix)]
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct NewSessionDraft {
    pub name: String,
    pub tool: HarnessId,
    pub root_dir: String,
    pub create_directory: bool,
    pub instructions: String,
    pub model: String,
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
    CopyFrom,
    Instructions,
    Advanced,
    Model,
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
        "Tab/↑↓ move · ←→ select · Enter next/submit · Ctrl-S create · Esc cancel";
    const FOOTER_MED: &str = "↑↓ move · ←→ select · Enter next · Ctrl-S create · Esc quit";
    const FOOTER_SHORT: &str = "↑↓ move · ←→ pick · ^S create · Esc quit";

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

    pub fn pad_box_line(content: &str, inner: usize) -> String {
        let used = visible_width(content);
        if used > inner {
            let clipped = truncate_ansi(content, inner);
            let pad = inner.saturating_sub(visible_width(&clipped));
            format!("{BORDER}│{RESET} {clipped}{} {BORDER}│{RESET}", " ".repeat(pad))
        } else {
            let pad = inner - used;
            format!("{BORDER}│{RESET} {content}{} {BORDER}│{RESET}", " ".repeat(pad))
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
        cursors: &[usize; 8],
        error: &str,
        term_cols: usize,
    ) -> Vec<String> {
        let cols = if term_cols < 52 {
            term_cols.max(24)
        } else {
            term_cols.min(96)
        };
        let inner = cols.saturating_sub(4);
        let label_w = if inner < 48 { 13usize } else { 14usize };
        let input_w = inner.saturating_sub(label_w + 3).max(8);
        let top_bar = "─".repeat(inner + 2);
        let mut lines = Vec::new();
        lines.push(format!("{BORDER}╭{top_bar}╮{RESET}"));

        let title_prefix = format!("{BOLD}{ACCENT}Outpost{RESET} {BOLD}{FG}New session{RESET}");
        let header_cwd_budget = inner.saturating_sub(21);
        let header = if header_cwd_budget >= 4 {
            format!(
                "{title_prefix}  {MUTED}{}{RESET}",
                truncate_str(&opts.initial_cwd.to_string_lossy(), header_cwd_budget)
            )
        } else {
            truncate_ansi(&title_prefix, inner)
        };
        lines.push(pad_box_line(&header, inner));
        lines.push(format!("{BORDER}├{top_bar}┤{RESET}"));

        let push_row = |lines: &mut Vec<String>, id: FieldId, label: &str, body: &str| {
            let active = focused == id;
            let marker = if active { format!("{ACCENT}▸{RESET}") } else { " ".into() };
            let lbl = if active {
                format!("{BOLD}{ACCENT}{label:<label_w$}{RESET}")
            } else {
                format!("{MUTED}{label:<label_w$}{RESET}")
            };
            lines.push(pad_box_line(&format!("{marker} {lbl} {body}"), inner));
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
            &mut lines,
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
        push_row(&mut lines, FieldId::Tool, "Coding tool", &tool_rows[0]);
        for row in &tool_rows[1..] {
            lines.push(pad_box_line(&format!("{cont_prefix} {row}"), inner));
        }
        if !opts.missing_tools.is_empty() && focused == FieldId::Tool {
            let missing = format!(
                "Not installed: {}",
                opts.missing_tools.iter().map(|t| t.label()).collect::<Vec<_>>().join(", ")
            );
            lines.push(pad_box_line(
                &format!("{cont_prefix} {DIM}{}{RESET}", truncate_str(&missing, input_w)),
                inner,
            ));
        }

        let exists = dir_exists(&draft.root_dir, opts.initial_cwd);
        let (dir_status, dir_badge_w) = if draft.root_dir.trim().is_empty() {
            (String::new(), 0usize)
        } else if exists {
            (format!(" {GREEN}exists{RESET}"), 7usize)
        } else {
            (format!(" {AMBER}new{RESET}"), 4usize)
        };
        let dir_w = input_w.saturating_sub(dir_badge_w).max(4);
        push_row(
            &mut lines,
            FieldId::RootDir,
            "Directory",
            &format!(
                "{}{dir_status}",
                render_text_input(&draft.root_dir, cursors[1], dir_w, focused == FieldId::RootDir, "/path/to/project")
            ),
        );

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
            &mut lines,
            FieldId::CreateDirectory,
            "Create dir",
            &format!("{chk} {FG}{create_lbl}{RESET}"),
        );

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
            let body = if focused == FieldId::CopyFrom {
                format!("{ACCENT}‹ {RESET}{copy_lbl}{ACCENT} ›{RESET}")
            } else {
                copy_lbl
            };
            push_row(&mut lines, FieldId::CopyFrom, "Copy settings", &body);
        }

        push_row(
            &mut lines,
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

        let adv_full = "▸ Show advanced options (model, mode, args, env, MCP)";
        let adv_label = if advanced_open {
            truncate_str("▾ Hide advanced options", input_w)
        } else if str_display_width(adv_full) <= input_w {
            adv_full.to_owned()
        } else {
            truncate_str("▸ Show advanced options", input_w)
        };
        push_row(&mut lines, FieldId::Advanced, "Advanced", &format!("{MUTED}{adv_label}{RESET}"));

        if advanced_open {
            push_row(&mut lines, FieldId::Model, "Model", &render_text_input(&draft.model, cursors[3], input_w, focused == FieldId::Model, "Default model"));
            push_row(&mut lines, FieldId::Mode, "Mode", &render_text_input(&draft.mode, cursors[4], input_w, focused == FieldId::Mode, "Default mode"));
            push_row(&mut lines, FieldId::Args, "CLI args", &render_text_input(&draft.args, cursors[5], input_w, focused == FieldId::Args, "Extra arguments"));
            push_row(&mut lines, FieldId::EnvText, "Environment", &render_text_input(&draft.env_text, cursors[6], input_w, focused == FieldId::EnvText, "KEY=VALUE"));
            push_row(&mut lines, FieldId::McpText, "MCP JSON", &render_text_input(&draft.mcp_text, cursors[7], input_w, focused == FieldId::McpText, "{...} or @file.json"));
        }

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
        push_row(&mut lines, FieldId::Submit, "", &btn);

        if !error.is_empty() {
            lines.push(format!("{BORDER}├{top_bar}┤{RESET}"));
            lines.push(pad_box_line(&format!("{RED}{}{RESET}", truncate_str(error, inner)), inner));
        }
        lines.push(format!("{BORDER}├{top_bar}┤{RESET}"));
        let footer = if str_display_width(FOOTER_FULL) <= inner {
            FOOTER_FULL.to_owned()
        } else if str_display_width(FOOTER_MED) <= inner {
            FOOTER_MED.to_owned()
        } else {
            truncate_str(FOOTER_SHORT, inner)
        };
        lines.push(pad_box_line(&format!("{MUTED}{footer}{RESET}"), inner));
        lines.push(format!("{BORDER}╰{top_bar}╯{RESET}"));
        lines
    }
}

#[cfg(unix)]
mod unix_impl {
    use super::*;

    pub struct TuiTerminalGuard {
        saved: libc::termios,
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
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(b"\x1b[?1049h\x1b[?25l\x1b[?2004h");
                let _ = out.flush();
                Some(Self { saved })
            }
        }
    }

    impl Drop for TuiTerminalGuard {
        fn drop(&mut self) {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(b"\x1b[?2004l\x1b[?25h\x1b[?1049l");
            let _ = out.flush();
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.saved);
            }
        }
    }

    pub fn tty_cols() -> usize {
        unsafe {
            let mut ws: libc::winsize = std::mem::zeroed();
            if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
                return usize::from(ws.ws_col);
            }
        }
        80
    }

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

    pub fn parse_keys(chunk: &str) -> Vec<Key> {
        let mut keys = Vec::new();
        let bytes = chunk.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let rest = &chunk[i..];
            if let Some(after) = rest.strip_prefix("\x1b[200~") {
                if let Some(end) = after.find("\x1b[201~") {
                    keys.push(Key::Paste(after[..end].to_owned()));
                    i += 6 + end + 6;
                } else {
                    keys.push(Key::Paste(after.to_owned()));
                    i = bytes.len();
                }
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
            if rest.starts_with("\x1b[1~") {
                keys.push(Key::Home);
                i += 4;
                continue;
            }
            if rest.starts_with("\x1b[F") || rest.starts_with("\x1bOF") {
                keys.push(Key::End);
                i += 3;
                continue;
            }
            if rest.starts_with("\x1b[4~") {
                keys.push(Key::End);
                i += 4;
                continue;
            }
            if rest.starts_with("\x1b[3~") {
                keys.push(Key::Delete);
                i += 4;
                continue;
            }
            if rest.starts_with("\x1b[") {
                let mut j = 2;
                while j < rest.len()
                    && matches!(rest.as_bytes()[j], b'0'..=b'9' | b';' | b'?')
                {
                    j += 1;
                }
                if j < rest.len() {
                    i += j + 1;
                    continue;
                }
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

    pub fn field_str_mut(draft: &mut NewSessionDraft, f: FieldId) -> Option<&mut String> {
        match f {
            FieldId::Name => Some(&mut draft.name),
            FieldId::RootDir => Some(&mut draft.root_dir),
            FieldId::Instructions => Some(&mut draft.instructions),
            FieldId::Model => Some(&mut draft.model),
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
use layout::{dir_exists, render_frame, resolve_dir};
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
            || !draft.mode.trim().is_empty()
            || !draft.args.trim().is_empty()
            || !draft.env_text.trim().is_empty()
            || !draft.mcp_text.trim().is_empty();
        let mut error = String::new();
        let mut focused = FieldId::Name;

        let mut cursors: [usize; 8] = [
            draft.name.chars().count(),
            draft.root_dir.chars().count(),
            draft.instructions.chars().count(),
            draft.model.chars().count(),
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
                FieldId::Mode => Some(4),
                FieldId::Args => Some(5),
                FieldId::EnvText => Some(6),
                FieldId::McpText => Some(7),
                _ => None,
            }
        };

        let visible_fields = |advanced: bool| -> Vec<FieldId> {
            let mut list = vec![
                FieldId::Name,
                FieldId::Tool,
                FieldId::RootDir,
                FieldId::CreateDirectory,
            ];
            if !opts.existing_sessions.is_empty() {
                list.push(FieldId::CopyFrom);
            }
            list.push(FieldId::Instructions);
            list.push(FieldId::Advanced);
            if advanced {
                list.extend([
                    FieldId::Model,
                    FieldId::Mode,
                    FieldId::Args,
                    FieldId::EnvText,
                    FieldId::McpText,
                ]);
            }
            list.push(FieldId::Submit);
            list
        };

        let render = |draft: &NewSessionDraft,
                      focused: FieldId,
                      advanced_open: bool,
                      cursors: &[usize; 8],
                      error: &str| {
            let lines = render_frame(
                &opts,
                draft,
                focused,
                advanced_open,
                cursors,
                error,
                tty_cols(),
            );
            let mut out = std::io::stdout().lock();
            let _ = write!(out, "\x1b[H\x1b[2J{}", lines.join("\r\n"));
            let _ = out.flush();
        };

        render(&draft, focused, advanced_open, &cursors, &error);

        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 4096];
        loop {
            let n = match stdin.read(&mut buf) {
                Ok(0) | Err(_) => return Ok(None),
                Ok(n) => n,
            };
            let chunk = String::from_utf8_lossy(&buf[..n]);
            for key in parse_keys(&chunk) {
                error.clear();
                let fields = visible_fields(advanced_open);
                let idx = fields.iter().position(|&f| f == focused).unwrap_or(0);
                match key {
                    Key::CtrlC | Key::Escape => return Ok(None),
                    Key::CtrlS => {
                        if let Some((bad_field, msg)) = (opts.validate)(&draft) {
                            error = msg;
                            if let Some(bf) = bad_field {
                                if matches!(bf, FieldId::Model | FieldId::Mode | FieldId::Args | FieldId::EnvText | FieldId::McpText) {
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
                                    if matches!(bf, FieldId::Model | FieldId::Mode | FieldId::Args | FieldId::EnvText | FieldId::McpText) {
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
                        let right = matches!(key, Key::Right);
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
                            }
                            FieldId::CreateDirectory => {
                                draft.create_directory = !draft.create_directory;
                                create_dir_touched = true;
                            }
                            FieldId::CopyFrom if !opts.existing_sessions.is_empty() => {
                                let total = opts.existing_sessions.len() + 1;
                                let cur_idx = draft
                                    .copy_from_id
                                    .as_deref()
                                    .and_then(|id| opts.existing_sessions.iter().position(|s| s.id == id))
                                    .map(|p| p + 1)
                                    .unwrap_or(0);
                                let next = if right { (cur_idx + 1) % total } else { (cur_idx + total - 1) % total };
                                if next == 0 {
                                    draft.copy_from_id = None;
                                    draft.instructions.clear();
                                    draft.model.clear();
                                    draft.mode.clear();
                                    draft.args.clear();
                                    draft.env_text.clear();
                                    draft.mcp_text.clear();
                                } else {
                                    let src = &opts.existing_sessions[next - 1];
                                    draft.copy_from_id = Some(src.id.clone());
                                    draft.instructions = src.config.launch.instructions.clone().unwrap_or_default();
                                    draft.model = src.config.launch.model.clone().unwrap_or_default();
                                    draft.mode = src.config.launch.mode.clone().unwrap_or_default();
                                    draft.args = src.config.launch.args.clone();
                                    draft.env_text = (opts.format_env)(&src.config.launch.env);
                                    draft.mcp_text = if src.config.launch.mcp_servers.is_empty() {
                                        String::new()
                                    } else {
                                        serde_json::to_string(&src.config.launch.mcp_servers).unwrap_or_default()
                                    };
                                    if opts.installed_tools.contains(&src.tool) {
                                        draft.tool = src.tool;
                                    }
                                    if !draft.model.is_empty()
                                        || !draft.mode.is_empty()
                                        || !draft.args.is_empty()
                                        || !draft.env_text.is_empty()
                                        || !draft.mcp_text.is_empty()
                                    {
                                        advanced_open = true;
                                    }
                                }
                                cursors[2] = draft.instructions.chars().count();
                                cursors[3] = draft.model.chars().count();
                                cursors[4] = draft.mode.chars().count();
                                cursors[5] = draft.args.chars().count();
                                cursors[6] = draft.env_text.chars().count();
                                cursors[7] = draft.mcp_text.chars().count();
                            }
                            FieldId::Advanced => advanced_open = !advanced_open,
                            _ => {}
                        }
                    }
                    Key::Char(' ') if matches!(focused, FieldId::CreateDirectory | FieldId::Advanced) => {
                        if focused == FieldId::CreateDirectory {
                            draft.create_directory = !draft.create_directory;
                            create_dir_touched = true;
                        } else {
                            advanced_open = !advanced_open;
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
            instructions: String::new(),
            model: String::new(),
            mode: String::new(),
            args: String::new(),
            env_text: String::new(),
            mcp_text: String::new(),
            copy_from_id: None,
        }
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
        let default_name = |_: &Path| "demo".to_owned();
        let validate = |_: &NewSessionDraft| None;
        let format_env = |_: &BTreeMap<String, String>| String::new();

        for term_cols in [44usize, 52, 60, 64, 72, 80, 96, 120] {
            let expected_cols = if term_cols < 52 { term_cols.max(24) } else { term_cols.min(96) };
            for focused in [
                FieldId::Name,
                FieldId::Tool,
                FieldId::RootDir,
                FieldId::CopyFrom,
                FieldId::Advanced,
                FieldId::Submit,
            ] {
                for &tool in &HarnessId::ALL {
                    let mut draft = sample_draft();
                    draft.tool = tool;
                    let opts = TuiOptions {
                        initial: draft.clone(),
                        initial_cwd: cwd,
                        installed_tools: &HarnessId::ALL,
                        missing_tools: &[HarnessId::Deepseek, HarnessId::Antigravity],
                        existing_sessions: &existing,
                        default_name_for_dir: &default_name,
                        validate: &validate,
                        format_env: &format_env,
                    };
                    let cursors = [9, 13, 0, 0, 0, 0, 0, 0];
                    for advanced in [false, true] {
                        let lines = render_frame(
                            &opts,
                            &draft,
                            focused,
                            advanced,
                            &cursors,
                            "A validation error that might be fairly long on narrow terminals",
                            term_cols,
                        );
                        for (idx, line) in lines.iter().enumerate() {
                            assert_eq!(
                                visible_width(line),
                                expected_cols,
                                "line {idx} width mismatch at term_cols={term_cols}, focused={focused:?}, tool={tool:?}, advanced={advanced}: {:?}",
                                strip_ansi(line),
                            );
                        }
                        let plain_all = lines
                            .iter()
                            .map(|l| strip_ansi(l))
                            .collect::<Vec<_>>()
                            .join("\n");
                        for h in HarnessId::ALL {
                            if expected_cols >= 52 {
                                assert!(
                                    plain_all.contains(h.label()),
                                    "missing tool label {:?} at term_cols={term_cols}",
                                    h.label()
                                );
                            }
                        }
                    }
                }
            }
        }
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
            default_name_for_dir: &default_name,
            validate: &validate,
            format_env: &format_env,
        };
        let cursors = [draft.name.chars().count(), draft.root_dir.chars().count(), 0, 0, 0, 0, 0, 0];
        let lines = render_frame(&opts, &draft, FieldId::Name, false, &cursors, "", 64);
        for (idx, line) in lines.iter().enumerate() {
            assert_eq!(visible_width(line), 64, "CJK line {idx} overflowed: {:?}", strip_ansi(line));
        }
    }
}

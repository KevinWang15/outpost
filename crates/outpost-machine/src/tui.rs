//! Zero-dependency raw-mode ANSI interactive TUI for `outpost new`.
//!
//! Runs inside the alternate screen buffer and always restores terminal mode on drop.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
#[cfg(unix)]
use crate::state::expand_home_path;
use outpost_protocol::harness::HarnessId;
use std::collections::BTreeMap;
use std::io::IsTerminal;
#[cfg(unix)]
use std::io::{Read, Write};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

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

#[cfg(unix)]
mod unix_impl {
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

    pub fn resolve_dir(raw: &str, cwd: &Path) -> Option<PathBuf> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let expanded = expand_home_path(trimmed);
        if expanded.is_absolute() {
            Some(expanded)
        } else {
            Some(cwd.join(expanded))
        }
    }

    pub fn dir_exists(raw: &str, cwd: &Path) -> bool {
        resolve_dir(raw, cwd).is_some_and(|p| p.is_dir())
    }

    pub fn truncate_str(text: &str, max: usize) -> String {
        if max == 0 {
            return String::new();
        }
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= max {
            return text.to_owned();
        }
        if max == 1 {
            return "…".into();
        }
        let mut s: String = chars[..max - 1].iter().collect();
        s.push('…');
        s
    }

    pub fn visible_len(ansi: &str) -> usize {
        let mut len = 0usize;
        let mut in_esc = false;
        for ch in ansi.chars() {
            if in_esc {
                if matches!(ch, 'm' | 'K' | 'H') {
                    in_esc = false;
                }
                continue;
            }
            if ch == '\x1b' {
                in_esc = true;
                continue;
            }
            len += 1;
        }
        len
    }

    pub fn pad_box_line(content: &str, inner: usize) -> String {
        let used = visible_len(content);
        let pad = inner.saturating_sub(used);
        format!("{BORDER}│{RESET} {content}{} {BORDER}│{RESET}", " ".repeat(pad))
    }

    pub fn render_text_input(
        value: &str,
        cursor: usize,
        width: usize,
        focused: bool,
        placeholder: &str,
    ) -> String {
        let chars: Vec<char> = value.chars().collect();
        let clamped = cursor.min(chars.len());
        if chars.is_empty() && !focused {
            return format!("{DIM}{}{RESET}", truncate_str(placeholder, width));
        }
        let view_w = width.max(4);
        let start = if clamped >= view_w { clamped - view_w + 1 } else { 0 };
        let end = (start + view_w).min(chars.len());
        let slice = &chars[start..end];
        if !focused {
            let prefix = if start > 0 { "…" } else { "" };
            let body: String = slice.iter().collect();
            return format!("{FG}{}{RESET}", truncate_str(&format!("{prefix}{body}"), view_w));
        }
        let rel = clamped - start;
        let before: String = slice[..rel.min(slice.len())].iter().collect();
        let at = slice.get(rel).copied().unwrap_or(' ');
        let after: String = if rel < slice.len() {
            slice[rel + 1..].iter().collect()
        } else {
            String::new()
        };
        let tail = if chars.is_empty() && !placeholder.is_empty() {
            format!("{DIM}{}{RESET}", truncate_str(placeholder, view_w.saturating_sub(1)))
        } else {
            String::new()
        };
        format!("{FG}{before}\x1b[7m{at}\x1b[27m{FG}{after}{tail}{RESET}")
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
            let cols = tty_cols().clamp(52, 96);
            let inner = cols - 4;
            let label_w = 16usize;
            let input_w = inner.saturating_sub(label_w + 3).max(18);
            let top_bar = "─".repeat(inner + 2);
            let mut lines = Vec::new();
            lines.push(format!("{BORDER}╭{top_bar}╮{RESET}"));
            lines.push(pad_box_line(
                &format!(
                    "{BOLD}{ACCENT}Outpost{RESET} {BOLD}{FG}New session{RESET}  {MUTED}{}{RESET}",
                    truncate_str(&opts.initial_cwd.to_string_lossy(), inner.saturating_sub(22).max(10))
                ),
                inner,
            ));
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

            let dup = opts
                .existing_sessions
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(draft.name.trim()));
            let name_badge = if dup { format!(" {RED}exists{RESET}") } else { String::new() };
            let name_w = input_w.saturating_sub(if dup { 7 } else { 0 }).max(12);
            push_row(
                &mut lines,
                FieldId::Name,
                "Name",
                &format!(
                    "{}{name_badge}",
                    render_text_input(&draft.name, cursors[0], name_w, focused == FieldId::Name, "Refactor billing")
                ),
            );

            let pills: String = opts
                .installed_tools
                .iter()
                .map(|&id| {
                    let lbl = id.label();
                    if draft.tool == id && focused == FieldId::Tool {
                        format!("{INVERT_ACCENT} {lbl} {RESET}")
                    } else if draft.tool == id {
                        format!("{ACCENT_BG}{BOLD}{FG} {lbl} {RESET}")
                    } else {
                        format!("{MUTED}{lbl}{RESET}")
                    }
                })
                .collect::<Vec<_>>()
                .join("  ");
            push_row(&mut lines, FieldId::Tool, "Coding tool", &pills);
            if !opts.missing_tools.is_empty() && focused == FieldId::Tool {
                let missing = format!(
                    "Not installed: {}",
                    opts.missing_tools.iter().map(|t| t.label()).collect::<Vec<_>>().join(", ")
                );
                lines.push(pad_box_line(
                    &format!("  {} {DIM}{}{RESET}", " ".repeat(label_w), truncate_str(&missing, input_w)),
                    inner,
                ));
            }

            let exists = dir_exists(&draft.root_dir, opts.initial_cwd);
            let dir_status = if draft.root_dir.trim().is_empty() {
                String::new()
            } else if exists {
                format!(" {GREEN}exists{RESET}")
            } else {
                format!(" {AMBER}new{RESET}")
            };
            let dir_w = input_w.saturating_sub(if dir_status.is_empty() { 0 } else { 7 }).max(12);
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
            push_row(
                &mut lines,
                FieldId::CreateDirectory,
                "Create dir",
                &format!("{chk} {FG}Create directory if it does not exist{RESET}"),
            );

            if !opts.existing_sessions.is_empty() {
                let cur = draft
                    .copy_from_id
                    .as_deref()
                    .and_then(|id| opts.existing_sessions.iter().find(|s| s.id == id));
                let copy_lbl = match cur {
                    Some(s) => format!(
                        "{FG}{}{RESET}",
                        truncate_str(&format!("{} · {}", s.name, s.tool.label()), input_w.saturating_sub(6).max(12))
                    ),
                    None => format!("{DIM}None (start empty){RESET}"),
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
                &render_text_input(&draft.instructions, cursors[2], input_w, focused == FieldId::Instructions, "Optional standing instructions"),
            );

            let adv_label = if advanced_open { "▾ Hide advanced options" } else { "▸ Show advanced options (model, mode, args, env, MCP)" };
            push_row(&mut lines, FieldId::Advanced, "Advanced", &format!("{MUTED}{adv_label}{RESET}"));

            if advanced_open {
                push_row(&mut lines, FieldId::Model, "Model", &render_text_input(&draft.model, cursors[3], input_w, focused == FieldId::Model, "Default model"));
                push_row(&mut lines, FieldId::Mode, "Mode", &render_text_input(&draft.mode, cursors[4], input_w, focused == FieldId::Mode, "Default mode"));
                push_row(&mut lines, FieldId::Args, "CLI args", &render_text_input(&draft.args, cursors[5], input_w, focused == FieldId::Args, "Extra arguments"));
                push_row(&mut lines, FieldId::EnvText, "Environment", &render_text_input(&draft.env_text, cursors[6], input_w, focused == FieldId::EnvText, "KEY=VALUE"));
                push_row(&mut lines, FieldId::McpText, "MCP JSON", &render_text_input(&draft.mcp_text, cursors[7], input_w, focused == FieldId::McpText, "{...} or @file.json"));
            }

            let btn = if focused == FieldId::Submit {
                format!("{INVERT_ACCENT}  Create & Open Session  {RESET}")
            } else {
                format!("{ACCENT_BG}{BOLD}{FG}  Create & Open Session  {RESET}")
            };
            push_row(&mut lines, FieldId::Submit, "", &btn);

            if !error.is_empty() {
                lines.push(format!("{BORDER}├{top_bar}┤{RESET}"));
                lines.push(pad_box_line(&format!("{RED}{}{RESET}", truncate_str(error, inner)), inner));
            }
            lines.push(format!("{BORDER}├{top_bar}┤{RESET}"));
            lines.push(pad_box_line(
                &format!("{MUTED}Tab/↑↓ move · ←→ select · Enter next/submit · Ctrl-S create · Esc cancel{RESET}"),
                inner,
            ));
            lines.push(format!("{BORDER}╰{top_bar}╯{RESET}"));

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

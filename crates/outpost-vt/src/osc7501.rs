//! OSC 7501: Program Status Protocol scanner and parser (Ghostty spec).
//!   query:  `ESC ] 7501 ; ? (BEL | ST)`
//!   reply:  `ESC ] 7501 ; ?:states=idle,working,done,blocked,error:kinds=permission,question,auth (BEL | ST)`
//!   report: `ESC ] 7501 ; state=working:app=claude:progress=40 (BEL | ST)`

use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine;
use std::collections::HashMap;

const MAX_BODY_BYTES: usize = 4096 - "\x1b]7501;".len() - "\x1b\\".len();
const MAX_SKIP_BYTES: usize = 65_536;
const MAX_KEY_BYTES: usize = 16;
const MAX_APP_BYTES: usize = 32;
const MAX_ID_BYTES: usize = 128;
const MAX_ID_SEGMENT_BYTES: usize = 32;
const MAX_ID_DEPTH: usize = 8;
const MAX_TITLE_ENCODED_BYTES: usize = 256;
const MAX_TITLE_BYTES: usize = 192;
const MAX_MSG_ENCODED_BYTES: usize = 2732;
const MAX_MSG_BYTES: usize = 2048;

const OSC_7501_HEADER: &[u8] = b"7501;";
const QUERY_REPLY_BODY: &str =
    "?:states=idle,working,done,blocked,error:kinds=permission,question,auth";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramStatusState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatusReport {
    pub state: ProgramStatusState,
    pub id: Option<String>,
    pub app: Option<String>,
    pub kind: Option<String>,
    pub progress: Option<u8>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

impl ProgramStatusReport {
    pub fn format_detail(&self) -> Option<String> {
        match (self.title.as_deref(), self.msg.as_deref()) {
            (Some(t), Some(m)) if t != m => Some(format!("{t}: {m}")),
            (_, Some(m)) => Some(m.to_owned()),
            (Some(t), None) => Some(t.to_owned()),
            (None, None) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Osc7501Event {
    Query { bel: bool },
    Report(ProgramStatusReport),
}

/// Ordered output of streaming OSC 7501 scanning so `?` queries are answered before any
/// following DA1 probe reaches the VT parser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Osc7501Segment {
    Bytes(Vec<u8>),
    Event(Osc7501Event),
}

pub fn format_query_reply(bel: bool) -> Vec<u8> {
    let mut out = format!("\x1b]7501;{QUERY_REPLY_BODY}").into_bytes();
    if bel {
        out.push(0x07);
    } else {
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// Format an OSC 7501 program-status report sequence (BEL or ST terminated).
pub fn format_program_status_report(report: &ProgramStatusReport, bel: bool) -> Vec<u8> {
    let state = match report.state {
        ProgramStatusState::Idle => "idle",
        ProgramStatusState::Working => "working",
        ProgramStatusState::Done => "done",
        ProgramStatusState::Blocked => "blocked",
        ProgramStatusState::Error => "error",
        ProgramStatusState::Clear => "clear",
    };
    let mut fields = vec![format!("state={state}")];
    if let Some(ref id) = report.id {
        fields.push(format!("id={id}"));
    }
    if let Some(ref app) = report.app {
        fields.push(format!("app={app}"));
    }
    if let Some(ref kind) = report.kind {
        fields.push(format!("kind={kind}"));
    }
    if let Some(progress) = report.progress {
        fields.push(format!("progress={progress}"));
    }
    if let Some(ref title) = report.title {
        fields.push(format!("title={}", STANDARD_NO_PAD.encode(title.as_bytes())));
    }
    if let Some(ref msg) = report.msg {
        fields.push(format!("msg={}", STANDARD_NO_PAD.encode(msg.as_bytes())));
    }
    let term = if bel { "\x07" } else { "\x1b\\" };
    format!("\x1b]7501;{}{term}", fields.join(":")).into_bytes()
}

fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn trim_ascii(s: &str) -> &str {
    let bytes = s.as_bytes();
    let start = bytes.iter().position(|&b| !is_ascii_ws(b)).unwrap_or(bytes.len());
    let end = bytes.iter().rposition(|&b| !is_ascii_ws(b)).map(|i| i + 1).unwrap_or(start);
    &s[start..end]
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
}

fn is_valid_value(s: &str) -> bool {
    s.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b',' | b'/' | b'=' | b'-')
    })
}

fn valid_id(value: &str) -> bool {
    if value.len() > MAX_ID_BYTES {
        return false;
    }
    let mut count = 0;
    for segment in value.split('/') {
        count += 1;
        if count > MAX_ID_DEPTH || segment.len() > MAX_ID_SEGMENT_BYTES || !is_name(segment) {
            return false;
        }
    }
    true
}

fn parse_progress(value: &str) -> Option<u8> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed: u32 = value.parse().ok()?;
    (parsed <= 100).then_some(parsed as u8)
}

fn decode_base64_text(encoded: &str, max_bytes: usize) -> Option<String> {
    if encoded.is_empty() {
        return Some(String::new());
    }
    let body = if encoded.ends_with('=') {
        if !encoded.len().is_multiple_of(4) {
            return None;
        }
        let pad = if encoded.ends_with("==") { 2 } else { 1 };
        let stripped = &encoded[..encoded.len() - pad];
        if stripped.is_empty() || stripped.contains('=') {
            return None;
        }
        stripped
    } else {
        if encoded.len() % 4 == 1 {
            return None;
        }
        encoded
    };
    if !body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/') {
        return None;
    }
    let bytes = STANDARD_NO_PAD.decode(body).ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    if text
        .chars()
        .any(|c| (c as u32) <= 0x1f || ((c as u32) >= 0x7f && (c as u32) <= 0x9f))
    {
        return None;
    }
    Some(text)
}

pub fn parse_program_status(body: &str, bel: bool) -> Option<Osc7501Event> {
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    if body == "?" {
        return Some(Osc7501Event::Query { bel });
    }
    let mut last_values: HashMap<&str, &str> = HashMap::new();
    for pair in body.split(':') {
        let Some((raw_key, raw_value)) = pair.split_once('=') else {
            continue;
        };
        let key = trim_ascii(raw_key);
        let value = trim_ascii(raw_value);
        if key.len() > MAX_KEY_BYTES {
            return None;
        }
        match key {
            "id" if !valid_id(value) => return None,
            "app" if value.len() > MAX_APP_BYTES => return None,
            "title" if value.len() > MAX_TITLE_ENCODED_BYTES => return None,
            "msg" if value.len() > MAX_MSG_ENCODED_BYTES => return None,
            _ => {}
        }
        if is_valid_value(value) {
            last_values.insert(key, value);
        }
    }

    let state = match last_values.get("state").copied()? {
        "idle" => ProgramStatusState::Idle,
        "working" => ProgramStatusState::Working,
        "done" => ProgramStatusState::Done,
        "blocked" => ProgramStatusState::Blocked,
        "error" => ProgramStatusState::Error,
        "clear" => ProgramStatusState::Clear,
        _ => return None,
    };

    let title = match last_values.get("title").copied() {
        Some(raw) => {
            let decoded = decode_base64_text(raw, MAX_TITLE_BYTES)?;
            (!decoded.is_empty()).then_some(decoded)
        }
        None => None,
    };
    let msg = match last_values.get("msg").copied() {
        Some(raw) => {
            let decoded = decode_base64_text(raw, MAX_MSG_BYTES)?;
            (!decoded.is_empty()).then_some(decoded)
        }
        None => None,
    };
    let app = last_values.get("app").copied().filter(|v| is_name(v)).map(str::to_owned);
    let kind = if state == ProgramStatusState::Blocked {
        last_values
            .get("kind")
            .copied()
            .filter(|v| matches!(*v, "permission" | "question" | "auth"))
            .map(str::to_owned)
    } else {
        None
    };
    let progress = if matches!(state, ProgramStatusState::Working | ProgramStatusState::Blocked) {
        last_values.get("progress").copied().and_then(parse_progress)
    } else {
        None
    };
    let id = last_values.get("id").copied().map(str::to_owned);

    Some(Osc7501Event::Report(ProgramStatusReport { state, id, app, kind, progress, title, msg }))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Ground,
    Esc,
    Header(usize),
    Payload,
    PayloadEsc,
    /// Pass-through for 7-bit DCS/SOS/PM/APC control strings so embedded `7501;` text is untouched.
    OtherString,
    OtherStringEsc,
}

#[derive(Default)]
pub struct Osc7501Scanner {
    state: ScanState,
    pending: Vec<u8>,
    payload: Vec<u8>,
    oversized: bool,
    skipped: usize,
}

impl Osc7501Scanner {
    fn clear_payload(&mut self) {
        self.payload.clear();
        self.oversized = false;
        self.skipped = 0;
    }

    pub fn reset(&mut self) {
        self.state = ScanState::Ground;
        self.pending.clear();
        self.clear_payload();
    }

    fn finish_payload(&mut self, bel: bool) -> Option<Osc7501Event> {
        let event = if !self.oversized
            && let Ok(body) = std::str::from_utf8(&self.payload)
        {
            parse_program_status(body, bel)
        } else {
            None
        };
        self.clear_payload();
        event
    }

    /// Scans `bytes` in exact stream order, emitting interleaved `Bytes` and `Event` segments.
    /// Returns `None` on the fast path when `bytes` has no ESC byte and scanner is in `Ground`.
    pub fn scan_ordered(&mut self, bytes: &[u8]) -> Option<Vec<Osc7501Segment>> {
        if self.state == ScanState::Ground && !bytes.contains(&0x1b) {
            return None;
        }
        let mut segments = Vec::new();
        let mut out = Vec::with_capacity(bytes.len());
        let flush_out = |out: &mut Vec<u8>, segments: &mut Vec<Osc7501Segment>| {
            if !out.is_empty() {
                segments.push(Osc7501Segment::Bytes(std::mem::take(out)));
            }
        };
        for &b in bytes {
            match self.state {
                ScanState::Ground => {
                    if b == 0x1b {
                        self.pending.clear();
                        self.pending.push(0x1b);
                        self.state = ScanState::Esc;
                    } else {
                        out.push(b);
                    }
                }
                ScanState::Esc => match b {
                    b']' => {
                        self.pending.push(b']');
                        self.state = ScanState::Header(0);
                    }
                    b'P' | b'X' | b'^' | b'_' => {
                        out.extend_from_slice(&self.pending);
                        out.push(b);
                        self.pending.clear();
                        self.state = ScanState::OtherString;
                    }
                    0x1b => {
                        out.extend_from_slice(&self.pending);
                        self.pending.clear();
                        self.pending.push(0x1b);
                    }
                    _ => {
                        out.extend_from_slice(&self.pending);
                        out.push(b);
                        self.pending.clear();
                        self.state = ScanState::Ground;
                    }
                },
                ScanState::Header(idx) => {
                    if b == OSC_7501_HEADER[idx] {
                        self.pending.push(b);
                        if idx + 1 == OSC_7501_HEADER.len() {
                            self.pending.clear();
                            self.clear_payload();
                            self.state = ScanState::Payload;
                        } else {
                            self.state = ScanState::Header(idx + 1);
                        }
                    } else if b == 0x1b {
                        out.extend_from_slice(&self.pending);
                        self.pending.clear();
                        self.pending.push(0x1b);
                        self.state = ScanState::Esc;
                    } else {
                        out.extend_from_slice(&self.pending);
                        out.push(b);
                        self.pending.clear();
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::Payload => {
                    if b == 0x07 {
                        if let Some(ev) = self.finish_payload(true) {
                            flush_out(&mut out, &mut segments);
                            segments.push(Osc7501Segment::Event(ev));
                        }
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::PayloadEsc;
                    } else if b == 0x18 || b == 0x1a {
                        self.clear_payload();
                        self.state = ScanState::Ground;
                    } else if !self.oversized && self.payload.len() < MAX_BODY_BYTES {
                        self.payload.push(b);
                    } else {
                        self.oversized = true;
                        self.skipped += 1;
                        if self.skipped >= MAX_SKIP_BYTES {
                            self.clear_payload();
                            self.state = ScanState::Ground;
                        }
                    }
                }
                ScanState::PayloadEsc => {
                    if b == b'\\' {
                        if let Some(ev) = self.finish_payload(false) {
                            flush_out(&mut out, &mut segments);
                            segments.push(Osc7501Segment::Event(ev));
                        }
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.clear_payload();
                        self.pending.clear();
                        self.pending.push(0x1b);
                        self.state = ScanState::Esc;
                    } else if b == b']' {
                        self.clear_payload();
                        self.pending.clear();
                        self.pending.extend_from_slice(b"\x1b]");
                        self.state = ScanState::Header(0);
                    } else {
                        self.clear_payload();
                        out.push(0x1b);
                        out.push(b);
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::OtherString => {
                    if b == 0x18 || b == 0x1a {
                        out.push(b);
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::OtherStringEsc;
                    } else {
                        out.push(b);
                    }
                }
                ScanState::OtherStringEsc => match b {
                    b'\\' => {
                        out.push(0x1b);
                        out.push(b'\\');
                        self.state = ScanState::Ground;
                    }
                    b']' => {
                        self.pending.clear();
                        self.pending.extend_from_slice(b"\x1b]");
                        self.state = ScanState::Header(0);
                    }
                    b'P' | b'X' | b'^' | b'_' => {
                        out.push(0x1b);
                        out.push(b);
                        self.state = ScanState::OtherString;
                    }
                    0x1b => {
                        out.push(0x1b);
                    }
                    _ => {
                        out.push(0x1b);
                        out.push(b);
                        self.state = ScanState::Ground;
                    }
                },
            }
        }
        flush_out(&mut out, &mut segments);
        Some(segments)
    }

    /// Strips 7-bit OSC 7501 sequences from a UTF-8 PTY byte stream while preserving every other
    /// byte verbatim. Returns `None` for the filtered buffer on the fast path when no ESC byte
    /// is present.
    pub fn scan(&mut self, bytes: &[u8]) -> (Option<Vec<u8>>, Vec<Osc7501Event>) {
        let Some(segments) = self.scan_ordered(bytes) else {
            return (None, Vec::new());
        };
        let mut out = Vec::with_capacity(bytes.len());
        let mut events = Vec::new();
        for seg in segments {
            match seg {
                Osc7501Segment::Bytes(b) => out.extend_from_slice(&b),
                Osc7501Segment::Event(ev) => events.push(ev),
            }
        }
        (Some(out), events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc_7501_handles_queries_reports_chunking_and_preserves_other_escapes() {
        let mut scanner = Osc7501Scanner::default();

        let (filtered, events) = scanner.scan(b"plain output\r\n");
        assert!(filtered.is_none());
        assert!(events.is_empty());

        let stream = concat!(
            "\x1b]0;7501;state=working\x07",
            "\x1b]75010;state=working\x1b\\",
            "\x1bP7501;state=error\x1b\\",
            "\x1b]7501;?\x07",
            "\x1b]7501;?\x1b\\",
            "\x1b]7501;state=blocked:kind=permission:progress=42:app=claude:title=QXBwcm92ZQ:msg=UnVuIGJhc2g=\x1b\\",
            "\x1b]7501;state=working\x1b[32mvisible"
        )
        .as_bytes();

        let mut out = Vec::new();
        let mut all = Vec::new();
        for b in stream {
            let (f, ev) = scanner.scan(&[*b]);
            if let Some(buf) = f {
                out.extend_from_slice(&buf);
            } else {
                out.push(*b);
            }
            all.extend(ev);
        }

        assert_eq!(
            out,
            concat!(
                "\x1b]0;7501;state=working\x07",
                "\x1b]75010;state=working\x1b\\",
                "\x1bP7501;state=error\x1b\\",
                "\x1b[32mvisible"
            )
            .as_bytes()
        );
        assert_eq!(
            all,
            vec![
                Osc7501Event::Query { bel: true },
                Osc7501Event::Query { bel: false },
                Osc7501Event::Report(ProgramStatusReport {
                    state: ProgramStatusState::Blocked,
                    id: None,
                    app: Some("claude".into()),
                    kind: Some("permission".into()),
                    progress: Some(42),
                    title: Some("Approve".into()),
                    msg: Some("Run bash".into()),
                }),
            ]
        );
        assert_eq!(
            format_query_reply(false),
            b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"
        );
        assert_eq!(
            format_query_reply(true),
            b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x07"
        );
    }

    #[test]
    fn osc_7501_rejects_invalid_ids_and_control_chars_in_base64() {
        assert!(parse_program_status("state=working:id=bad id", false).is_none());
        assert!(parse_program_status("state=done:msg=aGkH", false).is_none());
        let sub = parse_program_status("state=working:id=task/1", false).unwrap();
        assert!(matches!(
            sub,
            Osc7501Event::Report(ProgramStatusReport { id: Some(ref id), .. }) if id == "task/1"
        ));
    }

    #[test]
    fn osc_7501_utf8_continuation_bytes_never_trap_scanner() {
        let mut scanner = Osc7501Scanner::default();
        let text = "┐←‘├”„‟▘▝▞▟中文";
        let mut stream = Vec::new();
        stream.extend_from_slice(b"\x1b]7501;state=working:app=codex\x1b\\");
        stream.extend_from_slice(text.as_bytes());
        stream.extend_from_slice(b"\x1b]7501;state=done:app=codex\x1b\\");
        stream.extend_from_slice(b"\x1b_unterminated\x1b]7501;state=idle:app=codex\x1b\\");

        let mut out = Vec::new();
        let mut events = Vec::new();
        for &b in &stream {
            let (f, ev) = scanner.scan(&[b]);
            if let Some(buf) = f {
                out.extend_from_slice(&buf);
            } else {
                out.push(b);
            }
            events.extend(ev);
        }

        assert_eq!(String::from_utf8(out).unwrap(), format!("{text}\x1b_unterminated"));
        assert_eq!(
            events
                .into_iter()
                .map(|e| match e {
                    Osc7501Event::Report(r) => r.state,
                    Osc7501Event::Query { .. } => panic!("unexpected query"),
                })
                .collect::<Vec<_>>(),
            vec![ProgramStatusState::Working, ProgramStatusState::Done, ProgramStatusState::Idle]
        );
    }

    #[test]
    fn osc_7501_ordered_preserves_interleaving_with_da1() {
        let mut scanner = Osc7501Scanner::default();
        let segs = scanner.scan_ordered(b"\x1b[c\x1b]7501;?\x07\x1b[>c").unwrap();
        assert_eq!(
            segs,
            vec![
                Osc7501Segment::Bytes(b"\x1b[c".to_vec()),
                Osc7501Segment::Event(Osc7501Event::Query { bel: true }),
                Osc7501Segment::Bytes(b"\x1b[>c".to_vec()),
            ]
        );
    }
}

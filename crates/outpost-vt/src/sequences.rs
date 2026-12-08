//! Atomic UTF-8 & VT sequence boundary framer.
//!
//! Only emits complete UTF-8 characters and complete VT escape/CSI/OSC/DCS/SOS/PM/APC
//! sequences so a Checkpoint v1 capture or injected OSC 52 clipboard frame can never split
//! a multi-byte character or an in-flight escape sequence.

/// Room for a 16 MiB base64-encoded inline image inside a single control string.
pub const MAX_CONTROL_STRING: usize = 24 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Text,
    Escape,
    Csi,
    String,
    StringEscape,
}

#[derive(Default)]
pub struct Sequences {
    /// Incomplete trailing UTF-8 byte sequence (at most 3 bytes).
    utf8_tail: [u8; 4],
    utf8_len: usize,
    pending: String,
    state: State,
    osc: bool,
}

impl Sequences {
    pub fn reset(&mut self) {
        self.utf8_len = 0;
        self.pending.clear();
        self.state = State::Text;
        self.osc = false;
    }

    /// Feeds raw PTY bytes and returns only complete UTF-8 / VT sequences.
    pub fn feed(&mut self, bytes: &[u8]) -> String {
        let text = self.decode_utf8_incremental(bytes);
        if text.is_empty() {
            return String::new();
        }
        // Fast path: already in ground text state with no ESC, CAN, SUB, or C1 control.
        if self.state == State::Text
            && self.pending.is_empty()
            && !text.chars().any(|c| {
                matches!(c, '\x1b' | '\x18' | '\x1a' | '\u{009b}' | '\u{0090}' | '\u{0098}' | '\u{009d}' | '\u{009e}' | '\u{009f}')
            })
        {
            return text;
        }
        let mut complete = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while !rest.is_empty() {
            if self.state == State::String {
                // Fast scan through control string body until a byte/char that can end it.
                let osc = self.osc;
                let end = rest
                    .char_indices()
                    .find_map(|(idx, ch)| {
                        let stop = matches!(ch, '\x1b' | '\u{009c}' | '\x18' | '\x1a')
                            || (osc && ch == '\x07');
                        stop.then_some(idx)
                    })
                    .unwrap_or(rest.len());
                let room = MAX_CONTROL_STRING.saturating_sub(self.pending.len());
                if end > room {
                    // Advance past `room` bytes (rounding down to char boundary) and cancel.
                    let mut cut = room;
                    while cut > 0 && !rest.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    rest = &rest[cut..];
                    self.cancel(&mut complete);
                    continue;
                }
                self.pending.push_str(&rest[..end]);
                rest = &rest[end..];
                if rest.is_empty() {
                    break;
                }
            }

            let Some(ch) = rest.chars().next() else {
                break;
            };
            rest = &rest[ch.len_utf8()..];
            self.pending.push(ch);
            let code = ch as u32;

            // ESC ends OSC/DCS even when the following char is not `\`; parse that escape normally.
            if self.state == State::StringEscape {
                self.state = State::Escape;
            }

            if ch == '\x18' || ch == '\x1a' {
                self.state = State::Text;
            } else if self.state == State::String {
                if ch == '\x1b' {
                    self.state = State::StringEscape;
                } else if ch == '\u{009c}' || (self.osc && ch == '\x07') {
                    self.state = State::Text;
                }
            } else if ch == '\x1b' {
                self.state = State::Escape;
            } else if self.state == State::Escape {
                if ch == '[' {
                    self.state = State::Csi;
                } else if matches!(ch, ']' | 'P' | 'X' | '^' | '_') {
                    self.osc = ch == ']';
                    self.state = State::String;
                } else if (0x30..=0x7e).contains(&code) {
                    self.state = State::Text;
                }
            } else if self.state == State::Csi {
                if (0x40..=0x7e).contains(&code) {
                    self.state = State::Text;
                }
            } else if ch == '\u{009b}' {
                self.state = State::Csi;
            } else if matches!(ch, '\u{0090}' | '\u{0098}' | '\u{009d}' | '\u{009e}' | '\u{009f}') {
                self.osc = ch == '\u{009d}';
                self.state = State::String;
            }

            if self.pending.len() > MAX_CONTROL_STRING {
                self.cancel(&mut complete);
            } else if self.state == State::Text {
                complete.push_str(&self.pending);
                self.pending.clear();
            }
        }
        complete
    }

    fn cancel(&mut self, complete: &mut String) {
        self.pending.clear();
        self.state = State::Text;
        complete.push('\x18');
    }

    fn decode_utf8_incremental(&mut self, bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return String::new();
        }
        let mut combined;
        let slice = if self.utf8_len == 0 {
            bytes
        } else {
            combined = Vec::with_capacity(self.utf8_len + bytes.len());
            combined.extend_from_slice(&self.utf8_tail[..self.utf8_len]);
            combined.extend_from_slice(bytes);
            self.utf8_len = 0;
            &combined
        };

        let mut out = String::with_capacity(slice.len());
        let mut remaining = slice;
        while !remaining.is_empty() {
            match std::str::from_utf8(remaining) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        // SAFETY: guaranteed valid UTF-8 prefix by `Utf8Error::valid_up_to`.
                        out.push_str(unsafe {
                            std::str::from_utf8_unchecked(&remaining[..valid_up_to])
                        });
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            out.push('\u{FFFD}');
                            remaining = &remaining[valid_up_to + invalid_len..];
                        }
                        None => {
                            // Incomplete multi-byte UTF-8 sequence at end of chunk: stash it.
                            let tail = &remaining[valid_up_to..];
                            self.utf8_tail[..tail.len()].copy_from_slice(tail);
                            self.utf8_len = tail.len();
                            break;
                        }
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_split_utf8_and_vt_sequences_atomically() {
        let mut seq = Sequences::default();
        // Split a 3-byte UTF-8 character '界' (e7 95 8c) and a CSI color sequence byte-by-byte.
        let full = "hi\x1b[38;2;10;20;30m界\x1b]2;title\x1b\\ok";
        let bytes = full.as_bytes();
        let mut collected = String::new();
        for &b in bytes {
            let chunk = seq.feed(&[b]);
            // While inside CSI or OSC, nothing partial leaks out.
            if !chunk.is_empty() {
                assert!(!chunk.ends_with('\x1b'));
            }
            collected.push_str(&chunk);
        }
        assert_eq!(collected, full);
    }

    #[test]
    fn handles_aborted_osc_followed_by_csi() {
        let mut seq = Sequences::default();
        assert_eq!(seq.feed(b"\x1b]2;unterminated"), "");
        assert_eq!(seq.feed(b"\x1b[31mred"), "\x1b]2;unterminated\x1b[31mred");
    }

    #[test]
    fn cancels_oversized_control_string() {
        let mut seq = Sequences::default();
        assert_eq!(seq.feed(b"\x1b]2;"), "");
        let huge = vec![b'A'; MAX_CONTROL_STRING + 10];
        let out = seq.feed(&huge);
        assert!(out.starts_with('\x18'));
        assert!(out.ends_with("AAAAAAAAAA"));
    }
}

//! Private OSC 7770 byte-stream scanner (`open-session` and interactive SSH bridge).

use outpost_protocol::osc::{
    parse_local_job_osc_data, parse_open_session_osc_data, parse_ssh_remote_payload,
    OpenSessionRequest, SshRemoteMessage, MAX_SSH_BRIDGE_PAYLOAD_BYTES,
};

const MAX_OSC_7770_PAYLOAD_BYTES: usize = MAX_SSH_BRIDGE_PAYLOAD_BYTES;
const MAX_OSC_7770_SKIP_BYTES: usize = 128 * 1024;
const OSC_7770_HEADER: &[u8] = b"7770;";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Osc7770Event {
    OpenSession(OpenSessionRequest),
    SshBridge(SshRemoteMessage),
    LocalJob(Option<String>),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Osc7770State {
    #[default]
    Ground,
    Esc,
    Header(usize),
    Payload,
    PayloadEsc,
}

pub struct Osc7770Scanner {
    state: Osc7770State,
    ssh_bridge_enabled: bool,
    pending: Vec<u8>,
    payload: Vec<u8>,
    oversized: bool,
    skipped: usize,
}

impl Default for Osc7770Scanner {
    fn default() -> Self {
        Self::new(true)
    }
}

impl Osc7770Scanner {
    pub fn new(ssh_bridge_enabled: bool) -> Self {
        Self {
            state: Osc7770State::Ground,
            ssh_bridge_enabled,
            pending: Vec::new(),
            payload: Vec::new(),
            oversized: false,
            skipped: 0,
        }
    }

    pub fn set_ssh_bridge_enabled(&mut self, enabled: bool) {
        self.ssh_bridge_enabled = enabled;
    }

    fn clear_payload(&mut self) {
        self.payload.clear();
        self.oversized = false;
        self.skipped = 0;
    }

    pub fn reset(&mut self) {
        self.state = Osc7770State::Ground;
        self.pending.clear();
        self.clear_payload();
    }

    fn finish_payload(&mut self, found: &mut Vec<Osc7770Event>) {
        if !self.oversized
            && let Ok(text) = std::str::from_utf8(&self.payload)
        {
            if let Some(req) = parse_open_session_osc_data(text) {
                found.push(Osc7770Event::OpenSession(req));
            } else if let Some(job) = parse_local_job_osc_data(text) {
                found.push(Osc7770Event::LocalJob(job));
            } else if self.ssh_bridge_enabled
                && let Some(msg) = parse_ssh_remote_payload(text)
            {
                found.push(Osc7770Event::SshBridge(msg));
            }
        }
        self.clear_payload();
    }

    /// Filters private Outpost OSC 7770 requests (`open-session` and `ssh` bridge frames)
    /// out of a live PTY byte stream while preserving every other byte verbatim.
    /// Returns `None` for the filtered buffer on the fast path when `bytes` can be
    /// passed directly to the VT parser with zero copying.
    pub fn scan(&mut self, bytes: &[u8]) -> (Option<Vec<u8>>, Vec<Osc7770Event>) {
        if self.state == Osc7770State::Ground && !bytes.contains(&0x1b) {
            return (None, Vec::new());
        }
        let mut out = Vec::with_capacity(bytes.len());
        let mut found = Vec::new();
        for &b in bytes {
            match self.state {
                Osc7770State::Ground => {
                    if b == 0x1b {
                        self.pending.clear();
                        self.pending.push(0x1b);
                        self.state = Osc7770State::Esc;
                    } else {
                        out.push(b);
                    }
                }
                Osc7770State::Esc => {
                    if b == b']' {
                        self.pending.push(b']');
                        self.state = Osc7770State::Header(0);
                    } else if b == 0x1b {
                        out.extend_from_slice(&self.pending);
                        self.pending.clear();
                        self.pending.push(0x1b);
                    } else {
                        out.extend_from_slice(&self.pending);
                        out.push(b);
                        self.pending.clear();
                        self.state = Osc7770State::Ground;
                    }
                }
                Osc7770State::Header(idx) => {
                    if b == OSC_7770_HEADER[idx] {
                        self.pending.push(b);
                        if idx + 1 == OSC_7770_HEADER.len() {
                            self.pending.clear();
                            self.clear_payload();
                            self.state = Osc7770State::Payload;
                        } else {
                            self.state = Osc7770State::Header(idx + 1);
                        }
                    } else if b == 0x1b {
                        out.extend_from_slice(&self.pending);
                        self.pending.clear();
                        self.pending.push(0x1b);
                        self.state = Osc7770State::Esc;
                    } else {
                        out.extend_from_slice(&self.pending);
                        out.push(b);
                        self.pending.clear();
                        self.state = Osc7770State::Ground;
                    }
                }
                Osc7770State::Payload => {
                    if b == 0x07 {
                        self.finish_payload(&mut found);
                        self.state = Osc7770State::Ground;
                    } else if b == 0x1b {
                        self.state = Osc7770State::PayloadEsc;
                    } else if b == 0x18 || b == 0x1a {
                        self.clear_payload();
                        self.state = Osc7770State::Ground;
                    } else if !self.oversized && self.payload.len() < MAX_OSC_7770_PAYLOAD_BYTES {
                        self.payload.push(b);
                    } else {
                        self.oversized = true;
                        self.skipped += 1;
                        if self.skipped >= MAX_OSC_7770_SKIP_BYTES {
                            self.clear_payload();
                            self.state = Osc7770State::Ground;
                        }
                    }
                }
                Osc7770State::PayloadEsc => {
                    if b == b'\\' {
                        self.finish_payload(&mut found);
                        self.state = Osc7770State::Ground;
                    } else if b == 0x1b {
                        self.clear_payload();
                        self.pending.clear();
                        self.pending.push(0x1b);
                        self.state = Osc7770State::Esc;
                    } else if b == b']' {
                        self.clear_payload();
                        self.pending.clear();
                        self.pending.extend_from_slice(b"\x1b]");
                        self.state = Osc7770State::Header(0);
                    } else {
                        self.clear_payload();
                        out.push(0x1b);
                        out.push(b);
                        self.state = Osc7770State::Ground;
                    }
                }
            }
        }
        (Some(out), found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use outpost_protocol::harness::HarnessId;
    use outpost_protocol::osc::encode_ssh_bridge_osc;

    #[test]
    fn osc_7770_scanner_extracts_open_session_and_ssh_bridge_across_chunks() {
        let make_seq = |payload: &serde_json::Value, st: bool| -> Vec<u8> {
            let encoded = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
            let mut bytes = format!("\x1b]7770;outpost;open-session;{encoded}").into_bytes();
            if st {
                bytes.extend_from_slice(b"\x1b\\");
            } else {
                bytes.push(0x07);
            }
            bytes
        };

        let mut scanner = Osc7770Scanner::default();

        let (filtered, found) = scanner.scan(b"hello world\r\n");
        assert!(filtered.is_none());
        assert!(found.is_empty());

        let standard =
            b"pre\x1b]0;Window Title\x07mid\x1b]52;c;aGk=\x07\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\post";
        let (filtered, found) = scanner.scan(standard);
        assert_eq!(filtered.as_deref(), Some(standard.as_slice()));
        assert!(found.is_empty());

        let sid1 = "11111111-2222-4333-8444-555555555555";
        let mut stream = b"before".to_vec();
        stream.extend_from_slice(&make_seq(
            &serde_json::json!({
                "v": 1,
                "sessionId": sid1,
                "origin": "https://outpost.example",
                "targetId": "tgt-1",
                "name": "my-app",
                "hostname": "devbox"
            }),
            false,
        ));
        let ssh_msg = SshRemoteMessage::Ready {
            v: 1,
            session: "sess-1".into(),
            tool: HarnessId::Claude,
            clipboard: true,
        };
        stream.extend_from_slice(encode_ssh_bridge_osc(&ssh_msg, true).as_bytes());
        stream.extend_from_slice(b"\x1b]7770;outpost;job;ssh root@10.9.185.84\x07");
        stream.extend_from_slice(b"\x1b]7770;outpost;job;\x07");
        stream.extend_from_slice(b"after");

        let mut out = Vec::new();
        let mut all_found = Vec::new();
        for &b in &stream {
            let (f, evs) = scanner.scan(&[b]);
            if let Some(bytes) = f {
                out.extend_from_slice(&bytes);
            } else {
                out.push(b);
            }
            all_found.extend(evs);
        }

        assert_eq!(out, b"beforeafter");
        assert_eq!(
            all_found,
            vec![
                Osc7770Event::OpenSession(OpenSessionRequest {
                    v: 1,
                    session_id: sid1.into(),
                    name: Some("my-app".into()),
                    tool: None,
                    origin: Some("https://outpost.example".into()),
                    target_id: Some("tgt-1".into()),
                    hostname: Some("devbox".into()),
                }),
                Osc7770Event::SshBridge(ssh_msg),
                Osc7770Event::LocalJob(Some("ssh root@10.9.185.84".into())),
                Osc7770Event::LocalJob(None),
            ]
        );
    }
}

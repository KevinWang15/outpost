//! Per-pane SSH bridge session + flow-controlled image paste state machine.

use base64::{Engine, engine::general_purpose::STANDARD};
use outpost_protocol::{
    files::ImageMediaType,
    osc::{
        SSH_IMAGE_CHUNK_BYTES, SshDesktopMessage, SshRemoteMessage, encode_ssh_bridge_input,
    },
    terminal::{ImagePasteDelivery, ImagePasteMode},
};

const IMAGE_WINDOW_CHUNKS: usize = 4;

struct ActiveTransfer {
    id: String,
    bytes: Vec<u8>,
    chunk_size: usize,
    acked: usize,
    sent: usize,
    timeout_token: u64,
}

/// Actions produced by the pure state machine for `Pane` to apply to the PTY / UI.
#[derive(Default)]
pub struct SshBridgeActions {
    pub send_frames: Vec<Vec<u8>>,
    pub notice: Option<String>,
    pub error: Option<String>,
    pub clear_activity: bool,
    pub schedule_timeout: Option<(u64, std::time::Duration)>,
}

#[derive(Default)]
pub struct SshBridgePane {
    session_nonce: Option<String>,
    transfer: Option<ActiveTransfer>,
    serial: u64,
    timeout_serial: u64,
}

impl SshBridgePane {
    pub fn session(&self) -> Option<&str> {
        self.session_nonce.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.session_nonce.is_some()
    }

    pub fn has_transfer(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn clear(&mut self) {
        self.session_nonce = None;
        self.transfer = None;
    }

    fn next_timeout_token(&mut self) -> u64 {
        self.timeout_serial = self.timeout_serial.wrapping_add(1);
        self.timeout_serial
    }

    pub fn begin_paste(
        &mut self,
        mime: &str,
        bytes: Vec<u8>,
        as_path: bool,
    ) -> Result<(u64, Vec<u8>), String> {
        let Some(nonce) = &self.session_nonce else {
            return Err("No SSH coding session is active in this terminal.".into());
        };
        let Some(mime) = ImageMediaType::from_mime(mime) else {
            return Err("That is not a PNG, JPEG, GIF, or WebP image.".into());
        };
        if self.transfer.is_some() {
            return Err("Wait for the previous image to finish.".into());
        }
        self.serial = self.serial.wrapping_add(1);
        let id = format!("img-{}", self.serial);
        let size = bytes.len();
        let frame = encode_ssh_bridge_input(&SshDesktopMessage::ImgBegin {
            v: 1,
            session: nonce.clone(),
            id: id.clone(),
            mime,
            size,
            mode: if as_path {
                ImagePasteMode::Path
            } else {
                ImagePasteMode::Attachment
            },
        })
        .into_bytes();
        let timeout_token = self.next_timeout_token();
        self.transfer = Some(ActiveTransfer {
            id,
            bytes,
            chunk_size: SSH_IMAGE_CHUNK_BYTES,
            acked: 0,
            sent: 0,
            timeout_token,
        });
        Ok((timeout_token, frame))
    }

    pub fn on_timeout(&mut self, token: u64) -> Option<(Option<Vec<u8>>, String)> {
        let transfer = self.transfer.as_ref()?;
        if transfer.timeout_token != token {
            return None;
        }
        let transfer = self.transfer.take().unwrap();
        let waiting_for_handshake = transfer.sent == 0 && transfer.acked == 0;
        if waiting_for_handshake {
            // The wrapper did not acknowledge the handshake in time; clear stale session state
            // so future pastes do not send control frames into an exited shell.
            self.session_nonce = None;
            return Some((
                None,
                "The remote SSH session did not answer the image paste request.".into(),
            ));
        }
        let cancel = encode_ssh_bridge_input(&SshDesktopMessage::ImgCancel {
            v: 1,
            id: transfer.id,
        })
        .into_bytes();
        Some((
            Some(cancel),
            "Image upload timed out. Try pasting again.".into(),
        ))
    }

    pub fn handle_remote(&mut self, msg: SshRemoteMessage) -> SshBridgeActions {
        let mut actions = SshBridgeActions::default();
        match msg {
            SshRemoteMessage::Ready { session, .. } => {
                self.transfer = None;
                self.session_nonce = Some(session);
            }
            SshRemoteMessage::Bye { session, .. } => {
                if self.session_nonce.as_deref() == Some(session.as_str()) {
                    self.session_nonce = None;
                    if self.transfer.take().is_some() {
                        actions.error =
                            Some("The coding tool exited before the image paste finished.".into());
                    }
                    actions.clear_activity = true;
                }
            }
            SshRemoteMessage::Shell { .. } => {
                // The remote shell prompt regained control (e.g. after SIGKILL on the wrapper).
                if self.session_nonce.take().is_some() {
                    if self.transfer.take().is_some() {
                        actions.error =
                            Some("The coding tool exited before the image paste finished.".into());
                    }
                    actions.clear_activity = true;
                }
            }
            SshRemoteMessage::ImgAck {
                id,
                next,
                chunk_size,
                ..
            } => {
                let Some(transfer) = self.transfer.as_mut() else {
                    return actions;
                };
                if transfer.id != id {
                    return actions;
                }
                if let Some(sz) = chunk_size {
                    transfer.chunk_size = sz.clamp(512, SSH_IMAGE_CHUNK_BYTES);
                }
                transfer.acked = transfer.acked.max(next.min(transfer.bytes.len()));
                let window = transfer.chunk_size * IMAGE_WINDOW_CHUNKS;
                while transfer.sent < transfer.bytes.len()
                    && transfer.sent.saturating_sub(transfer.acked) < window
                {
                    let end = (transfer.sent + transfer.chunk_size).min(transfer.bytes.len());
                    let data = STANDARD.encode(&transfer.bytes[transfer.sent..end]);
                    actions.send_frames.push(
                        encode_ssh_bridge_input(&SshDesktopMessage::ImgData {
                            v: 1,
                            id: transfer.id.clone(),
                            offset: transfer.sent,
                            data,
                        })
                        .into_bytes(),
                    );
                    transfer.sent = end;
                }
                let timeout = if transfer.sent >= transfer.bytes.len() {
                    std::time::Duration::from_secs(15)
                } else {
                    std::time::Duration::from_secs(10)
                };
                let next_token = self.next_timeout_token();
                if let Some(transfer) = self.transfer.as_mut() {
                    transfer.timeout_token = next_token;
                }
                actions.schedule_timeout = Some((next_token, timeout));
            }
            SshRemoteMessage::ImgDone {
                id,
                ok,
                delivery,
                message,
                ..
            } => {
                let matches = self.transfer.as_ref().is_some_and(|t| t.id == id);
                if !matches {
                    return actions;
                }
                self.transfer.take();
                if ok {
                    let pasted_path = delivery == Some(ImagePasteDelivery::Path);
                    actions.notice = Some(if pasted_path {
                        "Image path pasted".into()
                    } else {
                        "Image attached".into()
                    });
                } else {
                    actions.error = Some(message.unwrap_or_else(|| "Image paste failed.".into()));
                }
            }
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use outpost_protocol::harness::HarnessId;

    #[test]
    fn chunked_sliding_window_paste_succeeds_and_shell_clears_session() {
        let mut pane = SshBridgePane::default();
        assert!(!pane.is_active());

        pane.handle_remote(SshRemoteMessage::Ready {
            v: 1,
            session: "nonce1".into(),
            tool: HarnessId::Claude,
            clipboard: true,
        });
        assert!(pane.is_active());

        let payload = vec![0x89u8; 50_000];
        let (handshake_token, begin_frame) = pane
            .begin_paste("image/png", payload.clone(), false)
            .unwrap();
        assert!(begin_frame.starts_with("\u{E077}outpost;ssh;".as_bytes()));

        // Initial ack with 16 KiB chunks fills a 4-chunk window (all 4 chunks for 50 KiB).
        let actions = pane.handle_remote(SshRemoteMessage::ImgAck {
            v: 1,
            id: "img-1".into(),
            next: 0,
            chunk_size: Some(16_384),
        });
        assert_eq!(actions.send_frames.len(), 4);
        let (ack_token, ack_timeout) = actions.schedule_timeout.expect("ack refreshes timeout");
        assert_ne!(ack_token, handshake_token);
        assert_eq!(ack_timeout, std::time::Duration::from_secs(15));

        // A stale handshake timeout waking up after ImgAck must never abort the active upload.
        assert!(pane.on_timeout(handshake_token).is_none());
        assert!(pane.has_transfer());

        let done = pane.handle_remote(SshRemoteMessage::ImgDone {
            v: 1,
            id: "img-1".into(),
            ok: true,
            delivery: Some(ImagePasteDelivery::Clipboard),
            message: None,
        });
        assert_eq!(done.notice.as_deref(), Some("Image attached"));
        assert!(!pane.has_transfer());

        // Path delivery for a normal attachment paste reports Image path pasted without error.
        let (_hs_path, _) = pane.begin_paste("image/png", vec![2; 1024], false).unwrap();
        let done_path = pane.handle_remote(SshRemoteMessage::ImgDone {
            v: 1,
            id: "img-2".into(),
            ok: true,
            delivery: Some(ImagePasteDelivery::Path),
            message: None,
        });
        assert_eq!(done_path.notice.as_deref(), Some("Image path pasted"));
        assert!(!pane.has_transfer());

        // If ImgDone never arrives, only the latest timeout token cancels the transfer.
        let (hs2, _) = pane.begin_paste("image/png", vec![1; 1024], false).unwrap();
        let ack2 = pane.handle_remote(SshRemoteMessage::ImgAck {
            v: 1,
            id: "img-3".into(),
            next: 0,
            chunk_size: Some(16_384),
        });
        let (tok2, _) = ack2.schedule_timeout.unwrap();
        assert!(pane.on_timeout(hs2).is_none());
        let (cancel, err) = pane.on_timeout(tok2).expect("current token times out");
        assert!(cancel.is_some());
        assert!(err.contains("timed out"));

        // Shell prompt clears active wrapper state (SIGKILL recovery).
        let shell = pane.handle_remote(SshRemoteMessage::Shell { v: 1 });
        assert!(shell.clear_activity);
        assert!(!pane.is_active());
    }
}

//! A pane's screen updates as ordered typed events for its native terminal:
//! zero-copy `Bytes` live output, Checkpoint v1 restore chunks, geometry changes,
//! and clears, each followed by a barrier the pane acknowledges once applied.
use super::{Events, protocol::SessionActivity};
use crate::ServiceEvent;
use bytes::Bytes;
use outpost_protocol::terminal::{
    CHECKPOINT_VERSION, Checkpoint, MAX_CHECKPOINT_CHUNK_BYTES, valid_terminal_size,
};
use serde_json::{Value, json};
use std::collections::HashMap;

/// What to do once the pane has applied everything before a barrier.
#[derive(Debug)]
pub enum Done {
    /// Acknowledge this many bytes to the server, if the attempt is still current.
    Rendered { attempt: u64, length: usize },
    /// The server said `ready` and the pane has the whole checkpoint.
    Ready { attempt: u64 },
    /// The pane shows this activity: completions it reports may be acknowledged.
    Activity(SessionActivity),
}

/// Output events carry at most this many bytes per slice (zero-copy `Bytes::slice`).
const OUTPUT_CHUNK: usize = 65536;

pub struct Rendering {
    events: Events,
    in_checkpoint: bool,
    live: bool,
    callbacks: HashMap<u64, Done>,
}

impl Rendering {
    pub fn new(events: Events) -> Self {
        Self {
            events,
            in_checkpoint: false,
            live: false,
            callbacks: HashMap::new(),
        }
    }

    /// Start a new connection attempt.
    pub fn begin(&mut self) {
        self.dispose();
    }

    /// Forget the checkpoint and barriers of the previous attempt.
    pub fn dispose(&mut self) {
        self.in_checkpoint = false;
        self.callbacks.clear();
        self.live = false;
    }

    /// Emit a typed `ServiceEvent::Barrier` whose callback runs on `ServiceCommand::Ack`.
    pub fn barrier(&mut self, done: Done) {
        let seq = self.events.outbox.next_id();
        self.callbacks.insert(seq, done);
        self.events.send(ServiceEvent::Barrier {
            pane: self.events.pane,
            seq,
        });
    }

    /// Emit a JSON control event carrying `seq`; `done` runs when acknowledged.
    pub fn barrier_event(&mut self, done: Done, event: &str, payload: Value) {
        let seq = self.events.outbox.next_id();
        self.callbacks.insert(seq, done);
        let mut message = json!({ "seq": seq });
        if let (Some(message), Value::Object(fields)) = (message.as_object_mut(), payload) {
            message.extend(fields);
        }
        self.events.emit(event, message);
    }

    pub fn ack(&mut self, seq: u64) -> Option<Done> {
        self.callbacks.remove(&seq)
    }

    /// Live binary PTY output from the session (zero-copy `Bytes` slices).
    pub fn output(&mut self, bytes: Bytes, done: Done) -> Result<(), String> {
        if !self.live {
            return Err("Live output arrived before the checkpoint.".into());
        }
        let mut offset = 0;
        while offset < bytes.len() {
            let end = (offset + OUTPUT_CHUNK).min(bytes.len());
            self.events.send(ServiceEvent::Output {
                pane: self.events.pane,
                data: bytes.slice(offset..end),
            });
            offset = end;
        }
        self.barrier(done);
        Ok(())
    }

    /// Apply one Checkpoint v1 part (`Begin`, `Data`, `End`).
    /// Parts before `End` stream straight to the pane and return `Ok(Some(done))` so byte acks
    /// keep flowing smoothly during large restores; `End` places a rendering barrier.
    pub fn restore_checkpoint(
        &mut self,
        part: Checkpoint,
        done: Done,
        windowed: bool,
    ) -> Result<Option<Done>, String> {
        match &part {
            Checkpoint::Begin { version, cols, rows, .. } => {
                if (self.live && !windowed) || self.in_checkpoint {
                    return Err("Invalid checkpoint header".into());
                }
                if *version != CHECKPOINT_VERSION {
                    return Err(format!("Unsupported checkpoint version {version}"));
                }
                if !valid_terminal_size(*cols, *rows) {
                    return Err("Invalid checkpoint header".into());
                }
                self.live = false;
                self.in_checkpoint = true;
                self.events.send(ServiceEvent::Checkpoint {
                    pane: self.events.pane,
                    part,
                });
                Ok(Some(done))
            }
            Checkpoint::Data { data, .. } => {
                if !self.in_checkpoint {
                    return Err("Missing checkpoint header".into());
                }
                if data.len() > MAX_CHECKPOINT_CHUNK_BYTES {
                    return Err("Checkpoint chunk too large".into());
                }
                self.events.send(ServiceEvent::Checkpoint {
                    pane: self.events.pane,
                    part,
                });
                Ok(Some(done))
            }
            Checkpoint::End { footer } => {
                if !self.in_checkpoint {
                    return Err("Missing checkpoint header".into());
                }
                if footer.len() > MAX_CHECKPOINT_CHUNK_BYTES {
                    return Err("Checkpoint footer too large".into());
                }
                self.in_checkpoint = false;
                self.live = true;
                self.events.send(ServiceEvent::Checkpoint {
                    pane: self.events.pane,
                    part,
                });
                self.barrier(done);
                Ok(None)
            }
        }
    }

    /// Geometry change after restore.
    pub fn geometry(&mut self, cols: u16, rows: u16, done: Done) -> Result<(), String> {
        if !self.live || !valid_terminal_size(cols, rows) {
            return Err("Invalid terminal geometry".into());
        }
        self.events.send(ServiceEvent::Geometry {
            pane: self.events.pane,
            cols,
            rows,
        });
        self.barrier(done);
        Ok(())
    }

    /// Clear screen request after restore.
    pub fn clear(&mut self, done: Done) -> Result<(), String> {
        if !self.live {
            return Err("Unexpected clear".into());
        }
        self.events.send(ServiceEvent::Clear {
            pane: self.events.pane,
        });
        self.barrier(done);
        Ok(())
    }

    /// The server is ready: the checkpoint must be complete.
    pub fn flush(&mut self, done: Done) -> Result<(), String> {
        if !self.live {
            return Err("Incomplete terminal checkpoint".into());
        }
        self.barrier(done);
        Ok(())
    }
}

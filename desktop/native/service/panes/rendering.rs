//! A pane's screen updates as ordered events for its native terminal: live output,
//! size changes and clears, and the restore of a machine's checkpoint, each
//! followed by a barrier the pane acknowledges once it has applied them.
use super::{
    Events,
    checkpoint::{Buffer, Checkpoint, buffer_controls, modes, terminal_controls, truthy},
    protocol::{SessionActivity, scrollback_lines, terminal_size, utf16_len},
    serialize::{Cell, Row},
};
use crate::service::types::Scrollback;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};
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

/// Links longer than this stay out of the native terminal.
const MAX_LINK: usize = 8192;
/// Output events carry at most this many bytes.
const OUTPUT_CHUNK: usize = 65536;

pub struct Rendering {
    events: Events,
    history: u64,
    checkpoint: Option<Box<Checkpoint>>,
    live: bool,
    callbacks: HashMap<u64, Done>,
}

impl Rendering {
    pub fn new(events: Events) -> Self {
        Self {
            events,
            history: scrollback_lines(None),
            checkpoint: None,
            live: false,
            callbacks: HashMap::new(),
        }
    }

    fn emit(&self, event: &str, payload: Value) {
        self.events.emit(event, payload);
    }

    /// A new connection attempt that keeps `scrollback` lines.
    pub fn begin(&mut self, scrollback: Option<Scrollback>) {
        self.dispose();
        self.history = scrollback_lines(scrollback);
    }

    /// Forget the checkpoint and the barriers of the previous attempt.
    pub fn dispose(&mut self) {
        self.checkpoint = None;
        self.callbacks.clear();
        self.live = false;
    }

    /// Send `event` with a new sequence number; `done` runs when the pane acknowledges it.
    pub fn barrier(&mut self, done: Done, event: &str, payload: Value) {
        let seq = self.events.outbox.next_id();
        self.callbacks.insert(seq, done);
        let mut message = json!({ "seq": seq });
        if let (Some(message), Value::Object(fields)) = (message.as_object_mut(), payload) {
            message.extend(fields);
        }
        self.emit(event, message);
    }

    pub fn ack(&mut self, seq: u64) -> Option<Done> {
        self.callbacks.remove(&seq)
    }

    fn bytes(&self, bytes: &[u8]) {
        for chunk in bytes.chunks(OUTPUT_CHUNK) {
            self.emit("output", json!({ "data": STANDARD.encode(chunk) }));
        }
    }

    /// Live output from the session.
    pub fn output(&mut self, bytes: &[u8], done: Done) -> Result<(), String> {
        if !self.live {
            return Err("Live output arrived before the checkpoint.".into());
        }
        self.bytes(bytes);
        self.barrier(done, "barrier", json!({}));
        Ok(())
    }

    /// A `restore`, `geometry` or `clear` message. A checkpoint part before its end
    /// needs no barrier: its `done` comes back to run at once.
    pub fn restore(&mut self, message: &Map<String, Value>, done: Done) -> Result<Option<Done>, String> {
        let field = |name: &str| message.get(name).unwrap_or(&Value::Null);
        match field("type").as_str() {
            Some("geometry") => {
                let size = terminal_size(field("cols"), field("rows")).filter(|_| self.live);
                let (cols, rows) = size.ok_or("Invalid terminal geometry")?;
                self.emit("geometry", json!({ "cols": cols, "rows": rows }));
            }
            Some("clear") => {
                if !self.live {
                    return Err("Unexpected clear".into());
                }
                self.emit("clear", json!({}));
            }
            _ => {
                let part = field("checkpoint").as_object().ok_or("Invalid checkpoint part")?;
                let name = part.get("part").and_then(Value::as_str);
                if name == Some("begin") {
                    let header = terminal_size(&part["cols"], &part["rows"]);
                    if self.live || self.checkpoint.is_some() || header.is_none() {
                        return Err("Invalid checkpoint header".into());
                    }
                    self.checkpoint = Some(Box::new(Checkpoint::begin(part, self.history)?));
                    return Ok(Some(done));
                }
                let checkpoint = self.checkpoint.as_mut().ok_or("Missing checkpoint header")?;
                match name {
                    Some("links") => checkpoint.links(part)?,
                    Some("lines") => checkpoint.lines(part)?,
                    Some("end") => self.end()?,
                    _ => return Err("Invalid checkpoint part".into()),
                }
                if name != Some("end") {
                    return Ok(Some(done));
                }
            }
        }
        self.barrier(done, "barrier", json!({}));
        Ok(None)
    }

    /// The whole checkpoint has arrived: rebuild the pane's screen from it. Text and
    /// renditions go out as output, links and the exact cursor as their own events.
    fn end(&mut self) -> Result<(), &'static str> {
        let checkpoint = *self.checkpoint.take().expect("a checkpoint");
        let Checkpoint { cols, rows, state, serializers: [normal, alt], links, uris, .. } = checkpoint;
        let attributes = state.attributes.style();
        let cursor = |buffer: Buffer| {
            let b = state.buffer(buffer);
            (b.ybase + b.y, b.x)
        };
        let normal = normal.expect("the normal buffer is written");
        let normal = normal.finish(cursor(Buffer::Normal), attributes).ok_or("Invalid checkpoint length")?;
        let alt = match alt {
            Some(mut alt) => {
                // xterm fills an alternate buffer that has no rows when it switches to it.
                if alt.is_empty() {
                    for _ in 0..rows {
                        alt.push(Row { cells: vec![Cell::blank(); cols], wrapped: false });
                    }
                }
                Some(alt.finish(cursor(Buffer::Alt), attributes).ok_or("Invalid checkpoint length")?)
            }
            None => None,
        };
        self.emit("reset", json!({ "cols": cols, "rows": rows }));
        let metadata = |buffer: Buffer| {
            let b = state.buffer(buffer);
            self.bytes(buffer_controls(&state, b, cols, rows).as_bytes());
            // Link URIs are metadata, never terminal escapes.
            for chunk in links[buffer as usize].chunks(256) {
                let cells: Vec<Value> = chunk
                    .iter()
                    .filter_map(|&(line, col, id)| {
                        let uri =
                            uris.get(&u64::from(id)).filter(|u| !u.is_empty() && utf16_len(u) <= MAX_LINK)?;
                        Some(json!([line - b.ybase, col, id.to_string(), uri]))
                    })
                    .collect();
                self.emit("links", json!({ "cells": cells }));
            }
            self.emit("cursor", json!({ "x": b.x, "y": b.y }));
        };
        let modes = modes(&state);
        match alt {
            Some(alt) => {
                self.bytes(normal.as_bytes());
                metadata(Buffer::Normal);
                self.bytes(format!("\x1b[?1049h\x1b[H{alt}{modes}").as_bytes());
            }
            None => self.bytes((normal + &modes).as_bytes()),
        }
        metadata(state.active);
        self.bytes(terminal_controls(&state).as_bytes());
        if truthy(state.dec.get("origin")) {
            self.bytes(b"\x1b[?6h");
            let active = state.buffer(state.active);
            self.emit("cursor", json!({ "x": active.x, "y": active.y }));
        }
        self.live = true;
        Ok(())
    }

    /// The server is ready: the checkpoint must be complete.
    pub fn flush(&mut self, done: Done) -> Result<(), String> {
        if !self.live {
            return Err("Incomplete terminal checkpoint".into());
        }
        self.barrier(done, "barrier", json!({}));
        Ok(())
    }
}

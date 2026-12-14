//! Inspect traffic only at the Gateway. Neither the terminal broker nor the
//! application clients need a second protocol for a recorded connection.
use super::{Audit, Event, Frame, Recording};
use anyhow::Result;
use axum::extract::ws::Message;
use bytes::Bytes;
use outpost_protocol::terminal::{ClientMessage, ServerMessage};
use tokio_tungstenite::tungstenite::Message as Peer;

pub(in crate::gateway) struct SocketAudit<'a> {
    audit: &'a Audit,
    event: &'a Event,
    recording: Option<Recording>,
}

impl<'a> SocketAudit<'a> {
    pub async fn begin(audit: &'a Audit, event: &'a Event) -> Result<Self> {
        let recording = if audit.writer.is_some() && event.operation == crate::routes::TERMINAL {
            // The broker identifies the verified session in Hello. Commit the
            // start first, before even a failed launch can reach the server.
            Some(Recording::begin(audit, event.clone()).await?)
        } else {
            audit.commit(event).await?;
            None
        };
        Ok(Self { audit, event, recording })
    }

    async fn activity(&self, operation: &'static str, bytes: usize) -> Result<()> {
        let mut event = self.event.clone();
        event.operation = operation.into();
        event.bytes = bytes;
        self.audit.write(move |tx| event.append(tx)).await
    }

    pub async fn input(&self, message: &Peer) -> Result<()> {
        if self.audit.writer.is_none() {
            return Ok(());
        }
        let Some(recording) = &self.recording else {
            return self.activity("WS /api/chat input", message.len()).await;
        };
        let size = match message {
            Peer::Binary(data) => data.len(),
            Peer::Text(text) => {
                let message = serde_json::from_str::<ClientMessage>(text)?;
                // The broker rejects invalid requests. Keep untrusted transfer
                // sizes out of the journal until they pass the same bounds.
                if message.validate().is_err() {
                    return Ok(());
                }
                match message {
                    ClientMessage::Send { data, .. } | ClientMessage::Paste { data, .. } => {
                        data.len()
                    }
                    ClientMessage::FileRead { offset: 0, .. }
                    | ClientMessage::InlineImageRead { offset: 0, .. } => {
                        return self.activity("WS /api/terminal download", 0).await;
                    }
                    ClientMessage::FileWrite { offset: 0, size, .. } => {
                        return self.activity("WS /api/terminal upload", size as usize).await;
                    }
                    ClientMessage::ImageWrite { offset: 0, size, .. } => {
                        return self.activity("WS /api/terminal upload", size).await;
                    }
                    ClientMessage::FileRemove { .. } => {
                        return self.activity("WS /api/terminal remove", 0).await;
                    }
                    _ => return Ok(()),
                }
            }
            _ => return Ok(()),
        };
        recording.push(self.audit, vec![Frame::Input(size)]).await
    }

    pub async fn output(&mut self, messages: &[Message]) -> Result<()> {
        if self.audit.writer.is_none() {
            return Ok(());
        }
        let Some(recording) = &mut self.recording else {
            let size = messages
                .iter()
                .map(|m| match m {
                    Message::Binary(b) => b.len(),
                    Message::Text(t) => t.len(),
                    _ => 0,
                })
                .sum();
            return self.activity("WS /api/chat output", size).await;
        };
        let mut frames = Vec::with_capacity(messages.len());
        for message in messages {
            match message {
                Message::Binary(data) => frames.push(Frame::Output(data.clone())),
                Message::Text(text) => match serde_json::from_str::<ServerMessage>(text)? {
                    ServerMessage::Hello { target, session, .. } => {
                        recording.identify(self.audit, target.id, session.id).await?;
                    }
                    screen @ (ServerMessage::Restore { .. }
                    | ServerMessage::Geometry { .. }
                    | ServerMessage::Clear
                    | ServerMessage::Ready) => {
                        frames.push(Frame::Screen(Bytes::from(serde_json::to_vec(&screen)?)));
                    }
                    // Never archive resume tickets, file contents, signals or activity text.
                    ServerMessage::Activity { .. }
                    | ServerMessage::Deliveries { .. }
                    | ServerMessage::Result { .. }
                    | ServerMessage::Signal { .. }
                    | ServerMessage::Closed { .. } => {}
                },
                _ => {}
            }
        }
        if !frames.is_empty() {
            recording.push(self.audit, frames).await?;
        }
        Ok(())
    }

    pub async fn finish(self, reason: &'static str, status: u16) -> Result<()> {
        if let Some(recording) = self.recording {
            recording.finish(self.audit, reason, status).await
        } else {
            let mut end = self.event.clone();
            end.status = Some(status);
            self.audit.commit(&end).await
        }
    }
}

//! Zero-copy 5-byte binary frame codec shared across node connections, PTY sockets, and chat sockets.
//!
//! Wire layout: `[1B ASCII kind ('I'|'O'|'C'|'D')][4B big-endian u32 payload length][payload bytes]`.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::Serialize;
use std::fmt;

pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
pub const FRAME_HEADER_LEN: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameKind {
    /// Raw terminal input bytes (client -> PTY).
    Input = b'I',
    /// Raw terminal output bytes (PTY -> client).
    Output = b'O',
    /// UTF-8 JSON control envelope.
    Control = b'C',
    /// Multiplexed node stream data (`[4B BE u32 stream_id][payload]`).
    Data = b'D',
}

impl FrameKind {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            b'I' => Some(Self::Input),
            b'O' => Some(Self::Output),
            b'C' => Some(Self::Control),
            b'D' => Some(Self::Data),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub payload: Bytes,
}

impl Frame {
    pub fn input(payload: Bytes) -> Self {
        Self { kind: FrameKind::Input, payload }
    }

    pub fn output(payload: Bytes) -> Self {
        Self { kind: FrameKind::Output, payload }
    }

    pub fn control(payload: Bytes) -> Self {
        Self { kind: FrameKind::Control, payload }
    }

    pub fn data(payload: Bytes) -> Self {
        Self { kind: FrameKind::Data, payload }
    }

    /// Encode this frame into its 5-byte header + payload wire representation.
    pub fn encode(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(FRAME_HEADER_LEN + self.payload.len());
        buf.put_u8(self.kind as u8);
        buf.put_u32(self.payload.len() as u32);
        buf.extend_from_slice(&self.payload);
        buf.freeze()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    InvalidKind(u8),
    TooLarge(usize),
    InvalidDataStreamHeader,
    Serialize(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKind(b) => write!(f, "invalid frame kind byte: 0x{b:02x}"),
            Self::TooLarge(len) => write!(f, "frame payload {len} exceeds maximum {MAX_FRAME_BYTES}"),
            Self::InvalidDataStreamHeader => write!(f, "data frame missing 4-byte stream id"),
            Self::Serialize(msg) => write!(f, "failed to serialize control frame: {msg}"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Encode a single binary frame into a fresh `Bytes` buffer.
pub fn encode_frame(kind: FrameKind, payload: &[u8]) -> Result<Bytes, FrameError> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(payload.len()));
    }
    let mut buf = BytesMut::with_capacity(FRAME_HEADER_LEN + payload.len());
    buf.put_u8(kind as u8);
    buf.put_u32(payload.len() as u32);
    buf.extend_from_slice(payload);
    Ok(buf.freeze())
}

/// Encode a JSON control (`C`) frame.
pub fn encode_control<T: Serialize>(message: &T) -> Result<Bytes, FrameError> {
    let json = serde_json::to_vec(message).map_err(|e| FrameError::Serialize(e.to_string()))?;
    encode_frame(FrameKind::Control, &json)
}

/// Encode a multiplexed node data (`D`) frame (`[4B BE stream_id][bytes]`).
pub fn encode_stream_data(stream_id: u32, data: &[u8]) -> Result<Bytes, FrameError> {
    let total = 4usize.checked_add(data.len()).ok_or(FrameError::TooLarge(usize::MAX))?;
    if total > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(total));
    }
    let mut buf = BytesMut::with_capacity(FRAME_HEADER_LEN + total);
    buf.put_u8(FrameKind::Data as u8);
    buf.put_u32(total as u32);
    buf.put_u32(stream_id);
    buf.extend_from_slice(data);
    Ok(buf.freeze())
}

/// Split a `FrameKind::Data` payload into `(stream_id, zero-copy slice)`.
pub fn split_stream_data(mut payload: Bytes) -> Result<(u32, Bytes), FrameError> {
    if payload.len() < 4 {
        return Err(FrameError::InvalidDataStreamHeader);
    }
    let stream_id = payload.get_u32();
    Ok((stream_id, payload))
}

/// Incremental zero-copy streaming frame decoder backed by `BytesMut`.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buf: BytesMut,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self { buf: BytesMut::new() }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Pull the next complete frame if buffered, returning `Ok(None)` when more bytes are needed.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, FrameError> {
        if self.buf.len() < FRAME_HEADER_LEN {
            return Ok(None);
        }
        let kind_byte = self.buf[0];
        let kind = FrameKind::from_byte(kind_byte).ok_or(FrameError::InvalidKind(kind_byte))?;
        let len = u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge(len));
        }
        let total = FRAME_HEADER_LEN + len;
        if self.buf.len() < total {
            self.buf.reserve(total - self.buf.len());
            return Ok(None);
        }
        self.buf.advance(FRAME_HEADER_LEN);
        let payload = self.buf.split_to(len).freeze();
        Ok(Some(Frame { kind, payload }))
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Frame>, FrameError> {
        self.push(bytes);
        let mut frames = Vec::new();
        while let Some(frame) = self.next_frame()? {
            frames.push(frame);
        }
        Ok(frames)
    }

    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }
}

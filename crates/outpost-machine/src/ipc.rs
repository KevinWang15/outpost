//! Cross-platform async local IPC (`UnixListener`/`UnixStream` on POSIX; owner-only Named Pipes
//! on Windows) + framed control request/reply helpers.

use crate::error::{MachineError, MachineResult};
#[cfg(unix)]
use crate::state::ensure_private_dir;
use crate::state::StateDir;
use bytes::{Buf, BufMut, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use outpost_protocol::frame::{Frame, FrameKind, FRAME_HEADER_LEN, MAX_FRAME_BYTES};
use tokio_util::codec::{Decoder, Encoder, Framed};

/// `tokio_util::codec` adapter for Outpost's 5-byte binary frame wire format.
#[derive(Debug, Default, Clone, Copy)]
pub struct FrameCodec;

impl FrameCodec {
    pub fn new() -> Self {
        Self
    }
}

impl Decoder for FrameCodec {
    type Item = Frame;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        if src.len() < FRAME_HEADER_LEN {
            return Ok(None);
        }
        let kind_byte = src[0];
        let kind = FrameKind::from_byte(kind_byte).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid frame kind byte: 0x{kind_byte:02x}"),
            )
        })?;
        let len = u32::from_be_bytes([src[1], src[2], src[3], src[4]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame payload {len} exceeds maximum {MAX_FRAME_BYTES}"),
            ));
        }
        let total = FRAME_HEADER_LEN + len;
        if src.len() < total {
            src.reserve(total - src.len());
            return Ok(None);
        }
        src.advance(FRAME_HEADER_LEN);
        let payload = src.split_to(len).freeze();
        Ok(Some(Frame { kind, payload }))
    }
}

impl Encoder<Frame> for FrameCodec {
    type Error = io::Error;

    fn encode(&mut self, item: Frame, dst: &mut BytesMut) -> Result<(), Self::Error> {
        if item.payload.len() > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("frame payload {} exceeds maximum {MAX_FRAME_BYTES}", item.payload.len()),
            ));
        }
        dst.reserve(FRAME_HEADER_LEN + item.payload.len());
        dst.put_u8(item.kind as u8);
        dst.put_u32(item.payload.len() as u32);
        dst.extend_from_slice(&item.payload);
        Ok(())
    }
}
use serde::Serialize;
use serde_json::Value;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};

/// Unified async duplex stream for local machine IPC.
pub enum IpcStream {
    #[cfg(unix)]
    Unix(UnixStream),
    #[cfg(windows)]
    PipeServer(NamedPipeServer),
    #[cfg(windows)]
    PipeClient(NamedPipeClient),
}

impl AsyncRead for IpcStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_read(cx, buf),
            #[cfg(windows)]
            Self::PipeServer(s) => Pin::new(s).poll_read(cx, buf),
            #[cfg(windows)]
            Self::PipeClient(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for IpcStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_write(cx, buf),
            #[cfg(windows)]
            Self::PipeServer(s) => Pin::new(s).poll_write(cx, buf),
            #[cfg(windows)]
            Self::PipeClient(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_flush(cx),
            #[cfg(windows)]
            Self::PipeServer(s) => Pin::new(s).poll_flush(cx),
            #[cfg(windows)]
            Self::PipeClient(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_shutdown(cx),
            #[cfg(windows)]
            Self::PipeServer(s) => Pin::new(s).poll_shutdown(cx),
            #[cfg(windows)]
            Self::PipeClient(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// Cross-platform async local IPC listener.
pub struct IpcListener {
    #[cfg(unix)]
    inner: UnixListener,
    #[cfg(unix)]
    path: std::path::PathBuf,
    #[cfg(windows)]
    pipe_name: String,
    #[cfg(windows)]
    next: NamedPipeServer,
}

impl IpcListener {
    /// Bind a new local IPC endpoint for relative path `rel` under `state`.
    pub fn bind(state: &StateDir, rel: &str) -> MachineResult<Self> {
        #[cfg(unix)]
        {
            let full = state.path(rel);
            if let Some(parent) = full.parent() {
                ensure_private_dir(parent)?;
            }
            let _ = std::fs::remove_file(&full);
            let addr = state.unix_socket_address(rel)?;
            let inner = UnixListener::bind(&addr)?;
            let _ = std::fs::set_permissions(&full, std::fs::Permissions::from_mode(0o600));
            Ok(Self { inner, path: full })
        }
        #[cfg(windows)]
        {
            let pipe_name = state.windows_pipe_name(rel);
            let next = create_owner_only_pipe(&pipe_name, true)?;
            Ok(Self { pipe_name, next })
        }
    }

    /// Bind an atomic Unix socket (bind to temp path, then rename over `rel` so a newer
    /// `node` instance replaces any stale endpoint atomically).
    pub fn bind_atomic(state: &StateDir, rel: &str) -> MachineResult<(Self, Option<u64>)> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let final_path = state.path(rel);
            if let Some(parent) = final_path.parent() {
                ensure_private_dir(parent)?;
            }
            let tmp_rel = format!("{rel}.{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            let tmp_full = state.path(&tmp_rel);
            let tmp_addr = state.unix_socket_address(&tmp_rel)?;
            let inner = UnixListener::bind(&tmp_addr)?;
            let _ = std::fs::set_permissions(&tmp_full, std::fs::Permissions::from_mode(0o600));
            std::fs::rename(&tmp_full, &final_path)?;
            let ino = std::fs::metadata(&final_path).ok().map(|m| m.ino());
            Ok((Self { inner, path: final_path }, ino))
        }
        #[cfg(windows)]
        {
            let listener = Self::bind(state, rel)?;
            Ok((listener, None))
        }
    }

    pub async fn accept(&mut self) -> io::Result<IpcStream> {
        #[cfg(unix)]
        {
            let (stream, _) = self.inner.accept().await?;
            Ok(IpcStream::Unix(stream))
        }
        #[cfg(windows)]
        {
            self.next.connect().await?;
            let replacement = create_owner_only_pipe(&self.pipe_name, false)
                .map_err(|e| io::Error::other(e.message))?;
            let connected = std::mem::replace(&mut self.next, replacement);
            Ok(IpcStream::PipeServer(connected))
        }
    }

    /// Remove the underlying socket file on Unix if it still has `expected_inode` (or unconditionally
    /// if `expected_inode` is `None`).
    pub fn remove_file(&self, expected_inode: Option<u64>) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Some(ino) = expected_inode
                && std::fs::metadata(&self.path).ok().map(|m| m.ino()) != Some(ino)
            {
                return;
            }
            let _ = std::fs::remove_file(&self.path);
        }
        #[cfg(windows)]
        {
            let _ = expected_inode;
        }
    }
}

/// Connect to a local IPC endpoint for `rel`. Returns `Ok(None)` when nothing listens.
pub async fn connect(state: &StateDir, rel: &str) -> MachineResult<Option<IpcStream>> {
    #[cfg(unix)]
    {
        let addr = state.unix_socket_address(rel)?;
        match UnixStream::connect(&addr).await {
            Ok(s) => Ok(Some(IpcStream::Unix(s))),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }
    #[cfg(windows)]
    {
        let pipe_name = state.windows_pipe_name(rel);
        for _ in 0..20 {
            match ClientOptions::new().open(&pipe_name) {
                Ok(client) => return Ok(Some(IpcStream::PipeClient(client))),
                Err(e) if e.raw_os_error() == Some(2) => return Ok(None), // ERROR_FILE_NOT_FOUND
                Err(e) if e.raw_os_error() == Some(231) => {
                    // ERROR_PIPE_BUSY: wait briefly for next instance
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }
}

/// Send one framed control JSON message (`'C'`) and read one control reply.
/// Returns `Ok(None)` when nothing listens on `rel`.
pub async fn request<T: Serialize>(
    state: &StateDir,
    rel: &str,
    message: &T,
    timeout: Duration,
) -> MachineResult<Option<Value>> {
    let Some(stream) = connect(state, rel).await? else {
        return Ok(None);
    };
    let payload = Bytes::from(serde_json::to_vec(message)?);
    let mut framed = Framed::new(stream, FrameCodec::new());
    let work = async {
        framed.send(Frame::control(payload)).await?;
        while let Some(frame) = framed.next().await {
            let frame = frame?;
            if frame.kind != FrameKind::Control {
                continue;
            }
            let reply: Value = serde_json::from_slice(&frame.payload)?;
            if reply.get("type").and_then(Value::as_str) == Some("error") {
                let msg = reply
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("The session's process refused the request.");
                return Err(MachineError::conflict(msg));
            }
            return Ok(Some(reply));
        }
        Ok(None)
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(res) => res,
        Err(_) => Err(MachineError::bad_gateway("The session's process did not answer in time.")),
    }
}

#[cfg(windows)]
fn create_owner_only_pipe(pipe_name: &str, first: bool) -> MachineResult<NamedPipeServer> {
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // Build an owner-only SDDL DACL ("D:(A;;GA;;;OW)" + current user SID via SDDL).
    // Even simpler: "D:P(A;;GA;;;OW)(A;;GA;;;SY)" grants Full Control only to Owner & System!
    let sddl: Vec<u16> = "D:P(A;;GA;;;OW)\0".encode_utf16().collect();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    unsafe {
        let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1, // SDDL_REVISION_1
            &mut sd,
            ptr::null_mut(),
        );
        if ok == 0 {
            return Err(MachineError::internal("Could not build Windows pipe security descriptor."));
        }
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first).reject_remote_clients(true);
        let res = opts.create_with_security_attributes_raw(pipe_name, (&mut sa as *mut SECURITY_ATTRIBUTES).cast());
        LocalFree(sd as HLOCAL);
        let _ = (CloseHandle, GetCurrentProcess, OpenProcessToken, GetTokenInformation, TokenUser, TOKEN_QUERY);
        let _ = std::mem::size_of::<TOKEN_USER>();
        Ok(res?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ipc_listener_and_framed_request_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path());
        let mut listener = IpcListener::bind(&state, "run/test.sock").unwrap();
        let server = tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            let mut framed = Framed::new(stream, FrameCodec::new());
            let req = framed.next().await.unwrap().unwrap();
            let v: Value = serde_json::from_slice(&req.payload).unwrap();
            assert_eq!(v["type"], "ping");
            framed
                .send(Frame::control(Bytes::from_static(br#"{"type":"result","ok":true}"#)))
                .await
                .unwrap();
        });
        let reply = request(&state, "run/test.sock", &serde_json::json!({ "type": "ping" }), Duration::from_secs(2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply["ok"], true);
        server.await.unwrap();
    }
}

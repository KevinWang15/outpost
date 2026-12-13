//! 100% native Rust session clipboards across Linux (`x11rb` + private `Xvfb`),
//! macOS (`objc2-app-kit` `NSPasteboardItemDataProvider`), and Windows (Win32 OLE `IDataObject`).

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::run_with_pasteboard;
#[cfg(windows)]
mod windows;

use crate::error::{MachineError, MachineResult};
use crate::inline_images::TerminalImage;
use crate::state::StateDir;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use image::ImageFormat;
use outpost_protocol::files::ImageMediaType;
use outpost_protocol::harness::HarnessImagePaste;
use outpost_protocol::terminal::{ImagePasteDelivery, ImagePasteMode};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Arc;

pub const MAX_CLIPBOARD_PIXELS: u64 = 32 * 1024 * 1024;
pub const MAX_CLIPBOARD_COPY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct X11DisplayEnv {
    pub display: String,
    pub authority: String,
}

/// Apply private Xvfb display environment variables to a session's agent environment.
pub fn configure_clipboard_env(env: &mut BTreeMap<String, String>, x11: Option<&X11DisplayEnv>) {
    let Some(x11) = x11 else {
        return;
    };
    env.insert("DISPLAY".into(), x11.display.clone());
    if x11.authority.is_empty() {
        env.remove("XAUTHORITY");
    } else {
        env.insert("XAUTHORITY".into(), x11.authority.clone());
    }
    env.insert("XDG_SESSION_TYPE".into(), "x11".into());
    env.insert("GDK_BACKEND".into(), "x11".into());
    env.remove("WAYLAND_DISPLAY");
    env.remove("WAYLAND_SOCKET");
}

/// Encode validated UTF-8 clipboard bytes (`1..=1 MiB`) as an OSC 52 sequence.
pub fn encode_clipboard_osc52(utf8_bytes: &[u8]) -> Option<Vec<u8>> {
    if utf8_bytes.is_empty() || utf8_bytes.len() > MAX_CLIPBOARD_COPY_BYTES {
        return None;
    }
    if std::str::from_utf8(utf8_bytes).is_err() {
        return None;
    }
    let encoded = STANDARD.encode(utf8_bytes);
    Some(format!("\x1b]52;c;{encoded}\x07").into_bytes())
}

/// Validate pixel dimensions (`<= 32 MP`) and return PNG-encoded bytes (passthrough if already PNG).
pub fn ensure_png(img: &TerminalImage) -> MachineResult<Vec<u8>> {
    let fmt = match img.mime {
        ImageMediaType::Png => ImageFormat::Png,
        ImageMediaType::Jpeg => ImageFormat::Jpeg,
        ImageMediaType::Gif => ImageFormat::Gif,
        ImageMediaType::Webp => ImageFormat::WebP,
    };
    let (w, h) = image::ImageReader::with_format(Cursor::new(&img.bytes), fmt)
        .into_dimensions()
        .map_err(|_| MachineError::bad_request("Could not decode the clipboard image."))?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_CLIPBOARD_PIXELS {
        return Err(MachineError::bad_request("Clipboard image exceeds the pixel limit."));
    }
    if img.mime == ImageMediaType::Png {
        return Ok(img.bytes.clone());
    }
    let decoded = image::ImageReader::with_format(Cursor::new(&img.bytes), fmt)
        .decode()
        .map_err(|_| MachineError::bad_request("Could not decode the clipboard image."))?;
    let mut out = Cursor::new(Vec::new());
    decoded
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|_| MachineError::internal("Could not encode clipboard PNG."))?;
    Ok(out.into_inner())
}

/// Platform clipboard session handle.
pub struct TerminalClipboard {
    #[cfg(target_os = "linux")]
    inner: linux::LinuxClipboard,
    #[cfg(target_os = "macos")]
    inner: macos::MacClipboard,
    #[cfg(windows)]
    inner: windows::WinClipboard,
}

impl TerminalClipboard {
    /// Open a native clipboard for the current platform (returns `None` on Linux if `Xvfb` is
    /// unavailable so callers cleanly fall back to path pasting).
    pub async fn open(
        state: &StateDir,
        path_env: Option<&str>,
        on_copy: Option<Arc<dyn Fn(Vec<u8>) + Send + Sync>>,
    ) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            linux::LinuxClipboard::open(state, path_env, on_copy)
                .await
                .map(|inner| Self { inner })
        }
        #[cfg(target_os = "macos")]
        {
            let _ = (path_env, on_copy);
            Some(Self { inner: macos::MacClipboard::new(state.clone()) })
        }
        #[cfg(windows)]
        {
            let _ = (path_env, on_copy);
            Some(Self { inner: windows::WinClipboard::new(state.clone()) })
        }
    }

    pub fn x11_env(&self) -> Option<&X11DisplayEnv> {
        #[cfg(target_os = "linux")]
        {
            Some(self.inner.x11_env())
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    /// Offer `image` on the clipboard, invoke `send_key` once offered, and return `Ok(true)` if
    /// the coding tool actually read image pixels or `Ok(false)` if unread / declined.
    pub async fn paste(
        &self,
        image: &TerminalImage,
        send_key: Box<dyn FnOnce() -> MachineResult<()> + Send>,
    ) -> MachineResult<bool> {
        self.inner.paste(image, send_key).await
    }

    pub fn close(&self) {
        self.inner.close();
    }
}

/// Unified image paste delivery pipeline shared by persistent PTY (`serve`) and `ssh-wrap`.
#[allow(clippy::too_many_arguments)]
pub async fn paste_terminal_image(
    image: &TerminalImage,
    mode: ImagePasteMode,
    strategy: HarnessImagePaste,
    exited: impl Fn() -> bool,
    held: impl Fn() -> bool,
    clipboard: Option<&TerminalClipboard>,
    send_key: impl FnOnce() -> MachineResult<()> + Send + 'static,
    paste_path: impl FnOnce(&TerminalImage) -> MachineResult<()>,
) -> MachineResult<ImagePasteDelivery> {
    if exited() {
        return Err(MachineError::conflict("The coding tool exited."));
    }
    if strategy == HarnessImagePaste::None {
        return Err(MachineError::bad_request(
            "This coding tool does not accept terminal image pastes.",
        ));
    }
    let deliver_path = || -> MachineResult<ImagePasteDelivery> {
        if exited() {
            return Err(MachineError::conflict("The coding tool exited."));
        }
        if held() {
            return Err(MachineError::conflict(
                "The agent is receiving a message. Paste again in a moment.",
            ));
        }
        paste_path(image)?;
        Ok(ImagePasteDelivery::Path)
    };
    if mode == ImagePasteMode::Path
        || strategy == HarnessImagePaste::Path
        || clipboard.is_none()
    {
        return deliver_path();
    }
    let cb = clipboard.unwrap();
    let delivered = cb.paste(image, Box::new(send_key)).await?;
    if delivered {
        Ok(ImagePasteDelivery::Clipboard)
    } else {
        deliver_path()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_validates_utf8_and_bounds() {
        assert!(encode_clipboard_osc52(b"").is_none());
        assert!(encode_clipboard_osc52(&[0xff, 0xfe]).is_none());
        assert_eq!(encode_clipboard_osc52(b"hello").unwrap(), b"\x1b]52;c;aGVsbG8=\x07");
    }
}

//! Session files, raster image types, preview classification, and transfer size limits.

use crate::validate::{has_control_chars, is_hex_lower};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::OnceLock;

/// Streaming session file upload limit (256 MiB).
pub const MAX_SESSION_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Streaming terminal upload limit (512 MiB).
pub const MAX_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// Sizes and offsets must round-trip through JSON numbers in web clients.
/// Upload limits apply when storing a file, not when reading one.
pub const MAX_SAFE_FILE_SIZE: u64 = (1 << 53) - 1;
/// Maximum stored files per managed session.
pub const MAX_SESSION_FILES: usize = 100;
/// Maximum raw image paste size (16 MiB).
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Chunk size for terminal file/image reads and writes (64 KiB).
pub const TERMINAL_FILE_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub enum ImageMediaType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/gif")]
    Gif,
    #[serde(rename = "image/webp")]
    Webp,
}

impl ImageMediaType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        match mime {
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            "image/gif" => Some(Self::Gif),
            "image/webp" => Some(Self::Webp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub enum StoredMediaType {
    #[serde(rename = "application/octet-stream")]
    OctetStream,
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/gif")]
    Gif,
    #[serde(rename = "image/webp")]
    Webp,
}

impl StoredMediaType {
    pub fn is_image(self) -> bool {
        !matches!(self, Self::OctetStream)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OctetStream => "application/octet-stream",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum SessionFileSource {
    Published,
    Received,
    Uploaded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionFile {
    pub id: String,
    pub name: String,
    pub created_at: String,
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub size: u64,
    pub media_type: StoredMediaType,
    pub source: SessionFileSource,
}

impl SessionFile {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !is_session_file_id(&self.id) {
            return Err("Invalid session file ID.");
        }
        if !is_valid_session_file_name(&self.name) {
            return Err("Invalid session file name.");
        }
        if self.size > MAX_SAFE_FILE_SIZE {
            return Err("Session file exceeds size limit.");
        }
        if self.created_at.is_empty() || self.created_at.len() > 80 {
            return Err("Invalid session file timestamp.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum PreviewKind {
    Image,
    Markdown,
    Text,
    Pdf,
    Html,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilePreviewsData {
    max_text_bytes: u64,
    max_page_bytes: u64,
    extensions: HashMap<String, PreviewKind>,
}

fn previews_data() -> &'static FilePreviewsData {
    static DATA: OnceLock<FilePreviewsData> = OnceLock::new();
    DATA.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared-data/filePreviews.json"))
            .expect("shared-data/filePreviews.json must be valid JSON")
    })
}

pub fn is_session_file_id(id: &str) -> bool {
    is_hex_lower(id, 32)
}

/// Filenames accepted by the target file store: no directories, `.` / `..`, or control chars.
pub fn is_valid_session_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 240
        && !has_control_chars(name)
        && !name.contains('/')
        && !name.contains('\\')
}

/// Sniff passive raster image format by magic bytes; everything else is `application/octet-stream`.
pub fn sniff_media_type(prefix: &[u8]) -> StoredMediaType {
    if prefix.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return StoredMediaType::Png;
    }
    if prefix.starts_with(&[0xff, 0xd8, 0xff]) {
        return StoredMediaType::Jpeg;
    }
    if prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a") {
        return StoredMediaType::Gif;
    }
    if prefix.len() >= 12 && &prefix[0..4] == b"RIFF" && &prefix[8..12] == b"WEBP" {
        return StoredMediaType::Webp;
    }
    StoredMediaType::OctetStream
}

pub fn preview_kind(name: &str, media_type: StoredMediaType) -> Option<PreviewKind> {
    if media_type.is_image() {
        return Some(PreviewKind::Image);
    }
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    previews_data().extensions.get(&ext).copied()
}

/// A naming convention for displaying interactive session files. This is
/// never a trust decision. Any user or agent can publish a file with this name.
pub const VISUALIZATION_SUFFIX: &str = ".viz.html";

/// A standalone viewer for untrusted HTML. Use an opaque-origin child even
/// when the host is a local file or a web view with no HTTP response headers.
pub fn sandboxed_html(title: &str, html: &str) -> String {
    fn escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }
    let title = escape(title);
    let content = escape(html);
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><title>{title}</title><style>html,body,iframe{{display:block;margin:0;border:0;width:100%;height:100%}}</style></head><body><iframe sandbox="allow-scripts" referrerpolicy="no-referrer" title="{title}" srcdoc="{content}"></iframe></body></html>"#
    )
}

pub fn preview_limit(kind: PreviewKind) -> u64 {
    let data = previews_data();
    match kind {
        PreviewKind::Image => MAX_IMAGE_BYTES as u64,
        PreviewKind::Markdown | PreviewKind::Text => data.max_text_bytes,
        PreviewKind::Pdf | PreviewKind::Html => data.max_page_bytes,
    }
}

pub fn image_problem(mime: &str, size: usize) -> Option<&'static str> {
    if ImageMediaType::from_mime(mime).is_none() {
        return Some("Only PNG, JPEG, GIF, and WebP images can be pasted.");
    }
    if size == 0 {
        return Some("This image is empty.");
    }
    if size > MAX_IMAGE_BYTES {
        return Some("Images must be at most 16 MiB.");
    }
    None
}

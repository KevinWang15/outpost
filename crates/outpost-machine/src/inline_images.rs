//! Inline image byte store (96 MiB LRU), iTerm2 + Kitty -> OSC 7502 rewriter, and
//! terminal viewer image/file upload buffers.

use crate::error::{MachineError, MachineResult};
use crate::files::{content_path, StoredFile};
use crate::state::StateDir;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use outpost_protocol::files::{
    image_problem, sniff_media_type, ImageMediaType, SessionFile, SessionFileSource,
    StoredMediaType, MAX_IMAGE_BYTES, TERMINAL_FILE_CHUNK,
};
use outpost_protocol::osc::{
    placement_sequence, remove_image_sequence, InlineImageCrop, InlineImagePlacement,
    InlineImageRemove,
};
use outpost_vt::inline_image::{image_box, image_header};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const INLINE_IMAGE_BUDGET: usize = 96 * 1024 * 1024;
const MAX_KITTY_ENCODED: usize = 4 * 1024 * 1024;
const MAX_KITTY_PIXELS: u64 = 4 * 1024 * 1024;
const MAX_KITTY_IMAGES: usize = 64;

/// Shared memory budget across all concurrent viewer image paste uploads in one `serve` process.
static RESERVED_IMAGE_UPLOAD_BYTES: AtomicUsize = AtomicUsize::new(0);

struct StoredInlineImage {
    mime: ImageMediaType,
    bytes: Vec<u8>,
    used: u64,
}

/// 96 MiB LRU store of inline images placed in a terminal session, evicting off-screen
/// images first before least-recently-used visible ones.
#[derive(Default)]
pub struct InlineImageStore {
    images: HashMap<String, StoredInlineImage>,
    total_bytes: usize,
    clock: u64,
}

impl InlineImageStore {
    pub fn add(
        &mut self,
        bytes: Vec<u8>,
        mime: ImageMediaType,
        kitty_id: Option<&str>,
        shown_ids: impl FnOnce() -> HashSet<String>,
    ) -> String {
        let mut hasher = Sha256::new();
        if let Some(kid) = kitty_id {
            hasher.update(format!("kitty:{kid}:").as_bytes());
        }
        hasher.update(&bytes);
        let id = crate::state::hex_encode(&hasher.finalize()[..16]);

        self.clock += 1;
        if let Some(known) = self.images.get_mut(&id) {
            known.used = self.clock;
            return id;
        }
        let len = bytes.len();
        self.images.insert(id.clone(), StoredInlineImage { mime, bytes, used: self.clock });
        self.total_bytes += len;
        if self.total_bytes > INLINE_IMAGE_BUDGET {
            self.trim(&id, shown_ids());
        }
        id
    }

    fn trim(&mut self, keep: &str, shown: HashSet<String>) {
        let mut order: Vec<(String, bool, u64)> = self
            .images
            .iter()
            .map(|(id, img)| (id.clone(), shown.contains(id), img.used))
            .collect();
        order.sort_by_key(|(_, is_shown, used)| (*is_shown, *used));
        for (id, _, _) in order {
            if self.total_bytes <= INLINE_IMAGE_BUDGET {
                break;
            }
            if id == keep {
                continue;
            }
            if let Some(removed) = self.images.remove(&id) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
    }

    pub fn read(&self, id: &str, offset: usize) -> Option<(ImageMediaType, usize, &[u8])> {
        let img = self.images.get(id)?;
        if offset >= img.bytes.len() || !offset.is_multiple_of(TERMINAL_FILE_CHUNK) {
            return None;
        }
        let end = (offset + TERMINAL_FILE_CHUNK).min(img.bytes.len());
        Some((img.mime, img.bytes.len(), &img.bytes[offset..end]))
    }
}

struct KittyUpload {
    id: String,
    cols: u16,
    rows: u16,
    crop_y: Option<u32>,
    crop_h: Option<u32>,
    chunks: Vec<String>,
    size: usize,
}

#[derive(Clone)]
struct KittyStoredImage {
    stored_id: String,
    cols: u16,
    rows: u16,
    height_px: u32,
}

#[derive(Default)]
struct KittyRewriter {
    upload: Option<KittyUpload>,
    images: HashMap<String, KittyStoredImage>,
    order: VecDeque<String>,
}

impl KittyRewriter {
    fn parse_cells(val: Option<&str>) -> Option<u16> {
        let s = val?;
        if s.is_empty() || s.len() > 3 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: u16 = s.parse().ok()?;
        (n > 0).then_some(n)
    }

    fn parse_px(val: Option<&str>) -> Option<u32> {
        let s = val?;
        if s.is_empty() || s.len() > 7 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }

    fn resolve_crop(y: Option<u32>, h: Option<u32>, img_h: u32) -> Option<InlineImageCrop> {
        if y.is_none() && h.is_none() {
            return None;
        }
        let y = y.unwrap_or(0);
        if y >= img_h {
            return None;
        }
        let h = h.unwrap_or(img_h - y).min(img_h - y);
        if h == 0 || (y == 0 && h == img_h) {
            return None;
        }
        Some(InlineImageCrop { y, h })
    }

    fn rewrite(
        &mut self,
        body: &str,
        store: &mut InlineImageStore,
        shown_ids: &mut dyn FnMut() -> HashSet<String>,
    ) -> String {
        if body.len() > 8192 {
            return String::new();
        }
        let (header, data) = body.split_once(';').unwrap_or((body, ""));
        let mut fields: HashMap<&str, &str> = HashMap::new();
        for pair in header.split(',') {
            if let Some((k, v)) = pair.split_once('=') {
                fields.insert(k, v);
            }
        }
        let id = fields.get("i").copied().unwrap_or("");
        match fields.get("a").copied() {
            Some("d") => {
                let del = fields.get("d").copied().unwrap_or("a");
                if del == "a" || del == "A" {
                    if del == "A" {
                        self.images.clear();
                        self.order.clear();
                        self.upload = None;
                    }
                    // Per Kitty graphics protocol, both `d=a` and `d=A` delete placements visible
                    // on the active screen; uppercase `A` additionally frees the stored Kitty IDs
                    // while leaving images already in scrollback intact (still backed by LRU store).
                    return remove_image_sequence(&InlineImageRemove::Visible);
                }
                if del == "i" || del == "I" {
                    let existing = self.images.get(id).cloned();
                    if del == "I" {
                        self.images.remove(id);
                        self.order.retain(|k| k != id);
                        if self.upload.as_ref().is_some_and(|u| u.id == id) {
                            self.upload = None;
                        }
                    }
                    return existing
                        .map(|entry| remove_image_sequence(&InlineImageRemove::Id(entry.stored_id)))
                        .unwrap_or_default();
                }
                return String::new();
            }
            Some("p") => {
                let Some(entry) = self.images.get(id).cloned() else {
                    return String::new();
                };
                if fields.get("C").copied() != Some("1") {
                    return String::new();
                }
                let cols = Self::parse_cells(fields.get("c").copied()).unwrap_or(entry.cols);
                let rows = Self::parse_cells(fields.get("r").copied()).unwrap_or(entry.rows);
                let crop = Self::resolve_crop(
                    Self::parse_px(fields.get("y").copied()),
                    Self::parse_px(fields.get("h").copied()),
                    entry.height_px,
                );
                return format!(
                    "{}{}",
                    remove_image_sequence(&InlineImageRemove::Id(entry.stored_id.clone())),
                    placement_sequence(&InlineImagePlacement {
                        id: entry.stored_id,
                        cols,
                        rows,
                        fixed: true,
                        crop,
                    })
                );
            }
            Some("T") => {
                self.upload = None;
                let valid_id = !id.is_empty()
                    && id.len() <= 10
                    && !id.starts_with('0')
                    && id.bytes().all(|b| b.is_ascii_digit());
                let (Some(cols), Some(rows)) = (
                    Self::parse_cells(fields.get("c").copied()),
                    Self::parse_cells(fields.get("r").copied()),
                ) else {
                    return String::new();
                };
                if !valid_id
                    || fields.get("f").copied() != Some("100")
                    || fields.get("t").copied().unwrap_or("d") != "d"
                    || fields.contains_key("o")
                    || fields.get("C").copied() != Some("1")
                    || fields.contains_key("U")
                {
                    return String::new();
                }
                self.upload = Some(KittyUpload {
                    id: id.to_owned(),
                    cols,
                    rows,
                    crop_y: Self::parse_px(fields.get("y").copied()),
                    crop_h: Self::parse_px(fields.get("h").copied()),
                    chunks: Vec::new(),
                    size: 0,
                });
            }
            Some(_) => return String::new(),
            None => {}
        }

        let Some(ref mut upload) = self.upload else {
            return String::new();
        };
        if !id.is_empty() && id != upload.id {
            return String::new();
        }
        let more = fields.get("m").copied().unwrap_or("0");
        let valid_b64 = data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
        if upload.size + data.len() > MAX_KITTY_ENCODED
            || upload.chunks.len() >= 2048
            || (more == "1" && data.is_empty())
            || !valid_b64
            || (more != "0" && more != "1")
        {
            self.upload = None;
            return String::new();
        }
        upload.chunks.push(data.to_owned());
        upload.size += data.len();
        if more == "1" {
            return String::new();
        }

        let finished = self.upload.take().unwrap();
        let combined = finished.chunks.concat();
        let Ok(bytes) = STANDARD.decode(combined.as_bytes()) else {
            return String::new();
        };
        let Some(hdr) = image_header(&bytes) else {
            return String::new();
        };
        if hdr.mime != ImageMediaType::Png
            || u64::from(hdr.width) * u64::from(hdr.height) > MAX_KITTY_PIXELS
        {
            return String::new();
        }

        let crop = Self::resolve_crop(finished.crop_y, finished.crop_h, hdr.height);
        let stored_id = store.add(bytes, hdr.mime, Some(&finished.id), shown_ids);
        let mut out = String::new();
        if let Some(prev) = self.images.remove(&finished.id) {
            out.push_str(&remove_image_sequence(&InlineImageRemove::Id(prev.stored_id)));
            self.order.retain(|k| k != &finished.id);
        }
        self.images.insert(
            finished.id.clone(),
            KittyStoredImage {
                stored_id: stored_id.clone(),
                cols: finished.cols,
                rows: finished.rows,
                height_px: hdr.height,
            },
        );
        self.order.push_back(finished.id);
        while self.images.len() > MAX_KITTY_IMAGES {
            if let Some(oldest) = self.order.pop_front() {
                self.images.remove(&oldest);
            }
        }
        out.push_str(&placement_sequence(&InlineImagePlacement {
            id: stored_id,
            cols: finished.cols,
            rows: finished.rows,
            fixed: true,
            crop,
        }));
        out
    }
}

/// Rewrites complete iTerm2 (`OSC 1337;File=`) and Kitty (`APC _G`) graphics commands into
/// compact `OSC 7502` placements backed by `InlineImageStore`.
#[derive(Default)]
pub struct InlineImageRewriter {
    tail: String,
    kitty: KittyRewriter,
}

impl InlineImageRewriter {
    pub fn rewrite(
        &mut self,
        text: &str,
        cols: u16,
        rows: u16,
        store: &mut InlineImageStore,
        mut shown_ids: impl FnMut() -> HashSet<String>,
    ) -> String {
        const ITERM_PREFIX: &str = "\x1b]1337;File=";
        const KITTY_PREFIX: &str = "\x1b_G";

        if !text.contains(ITERM_PREFIX) && !text.contains(KITTY_PREFIX) {
            self.append_tail(text);
            return text.to_owned();
        }

        let mut out = String::with_capacity(text.len());
        let mut from = 0usize;
        while from < text.len() {
            let slice = &text[from..];
            let iterm_pos = slice.find(ITERM_PREFIX);
            let kitty_pos = slice.find(KITTY_PREFIX);
            let (rel_start, is_kitty, prefix_len) = match (iterm_pos, kitty_pos) {
                (Some(a), Some(b)) if a <= b => (a, false, ITERM_PREFIX.len()),
                (Some(_), Some(b)) => (b, true, KITTY_PREFIX.len()),
                (Some(a), None) => (a, false, ITERM_PREFIX.len()),
                (None, Some(b)) => (b, true, KITTY_PREFIX.len()),
                (None, None) => break,
            };
            let start = from + rel_start;
            let body_start = start + prefix_len;
            let rest = &text[body_start..];
            let Some((end_rel, term_len, cancelled)) = find_control_end(rest, is_kitty) else {
                break;
            };
            if cancelled {
                // Keep scanning after the prefix without rewriting cancelled sequence.
                out.push_str(&text[from..body_start + end_rel + term_len]);
                from = body_start + end_rel + term_len;
                continue;
            }
            let before = &text[from..start];
            out.push_str(before);
            let preceding = if from == 0 {
                let mut combined = self.tail.clone();
                combined.push_str(before);
                tail_slice(&combined, 32).to_owned()
            } else {
                tail_slice(before, 32).to_owned()
            };
            let body = &rest[..end_rel];
            from = body_start + end_rel + term_len;
            if is_kitty {
                out.push_str(&self.kitty.rewrite(body, store, &mut shown_ids));
            } else if let Some(placement) =
                rewrite_iterm_image(body, &preceding, cols, rows, store, &mut shown_ids)
            {
                out.push_str(&placement_sequence(&placement));
            }
            self.tail.clear();
        }
        let remainder = &text[from..];
        out.push_str(remainder);
        self.append_tail(remainder);
        out
    }

    fn append_tail(&mut self, text: &str) {
        self.tail.push_str(text);
        if self.tail.len() > 32 {
            let sliced = tail_slice(&self.tail, 32).to_owned();
            self.tail = sliced;
        }
    }
}

fn tail_slice(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut idx = s.len() - max_bytes;
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    &s[idx..]
}

fn find_control_end(s: &str, is_kitty: bool) -> Option<(usize, usize, bool)> {
    for (idx, ch) in s.char_indices() {
        match ch {
            '\x18' | '\x1a' => return Some((idx, 1, true)),
            '\x07' if !is_kitty => return Some((idx, 1, false)),
            '\u{009c}' => return Some((idx, ch.len_utf8(), false)),
            '\x1b' => {
                if s.as_bytes().get(idx + 1) == Some(&b'\\') {
                    return Some((idx, 2, false));
                }
                return Some((idx, 1, true));
            }
            _ => {}
        }
    }
    None
}

fn rewrite_iterm_image(
    body: &str,
    before: &str,
    screen_cols: u16,
    screen_rows: u16,
    store: &mut InlineImageStore,
    shown_ids: &mut dyn FnMut() -> HashSet<String>,
) -> Option<InlineImagePlacement> {
    let (header_part, b64_part) = body.split_once(':')?;
    if header_part.len() > 2048 {
        return None;
    }
    let mut opts: HashMap<&str, &str> = HashMap::new();
    for field in header_part.split(';') {
        if let Some((k, v)) = field.split_once('=')
            && !k.is_empty()
        {
            opts.insert(k, v);
        }
    }
    if opts.get("inline").copied() != Some("1") {
        return None;
    }
    if b64_part.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 + 4 {
        return None;
    }
    let clean_b64: Vec<u8> = b64_part.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let bytes = STANDARD.decode(&clean_b64).ok()?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let hdr = image_header(&bytes)?;
    let (cols, mut rows) = image_box(
        opts.get("width").copied(),
        opts.get("height").copied(),
        opts.get("preserveAspectRatio").copied(),
        hdr.width,
        hdr.height,
        screen_cols,
        screen_rows,
    )?;

    // If a TUI reserved rows right before drawing (CSI n A) and left height auto, align within +-1 row.
    if matches!(opts.get("height").copied(), None | Some("auto"))
        && let Some(up_idx) = before.rfind("\x1b[")
        && before.ends_with('A')
    {
        let count_s = &before[up_idx + 2..before.len() - 1];
        if count_s.bytes().all(|b| b.is_ascii_digit()) {
            let count: u16 = if count_s.is_empty() { 1 } else { count_s.parse().unwrap_or(0) };
            let reserved = count.saturating_add(1);
            if reserved.abs_diff(rows) <= 1 && reserved <= screen_rows {
                rows = reserved;
            }
        }
    }

    let id = store.add(bytes, hdr.mime, None, shown_ids);
    Some(InlineImagePlacement { id, cols, rows, fixed: false, crop: None })
}

// ============================================================================================
// Viewer Image Paste Buffer (`TerminalImages`) & Streaming File Upload (`TerminalUploads`)
// ============================================================================================

#[derive(Clone, Debug)]
pub struct TerminalImage {
    pub mime: ImageMediaType,
    pub bytes: Vec<u8>,
}

struct PendingImageUpload {
    transfer: String,
    mime: String,
    bytes: Vec<u8>,
    offset: usize,
    last_activity: Instant,
}

/// Bounded in-memory image upload buffer per viewer (32 MiB process-wide budget, 30 s idle TTL).
#[derive(Default)]
pub struct TerminalImages {
    upload: Option<PendingImageUpload>,
    pasting: bool,
}

impl TerminalImages {
    pub fn close(&mut self) {
        if let Some(up) = self.upload.take() {
            RESERVED_IMAGE_UPLOAD_BYTES.fetch_sub(up.bytes.len(), Ordering::SeqCst);
        }
    }

    pub fn expire_if_stale(&mut self) {
        if let Some(ref up) = self.upload
            && up.last_activity.elapsed() >= Duration::from_secs(30)
        {
            self.close();
        }
    }

    pub fn write_b64_chunk(
        &mut self,
        transfer: &str,
        mime: &str,
        size: usize,
        offset: usize,
        chunk_b64: &str,
    ) -> MachineResult<()> {
        self.expire_if_stale();
        let expected = TERMINAL_FILE_CHUNK.min(size.saturating_sub(offset));
        let chunk = STANDARD
            .decode(chunk_b64.as_bytes())
            .map_err(|_| MachineError::bad_request("Invalid image chunk."))?;
        if chunk.len() != expected {
            self.close();
            return Err(MachineError::bad_request("Incomplete image chunk."));
        }
        self.write_bytes(transfer, mime, size, offset, &chunk)
    }

    pub fn write_bytes(
        &mut self,
        transfer: &str,
        mime: &str,
        size: usize,
        offset: usize,
        chunk: &[u8],
    ) -> MachineResult<()> {
        self.expire_if_stale();
        if self.pasting {
            return Err(MachineError::conflict("Wait for the current image paste."));
        }
        if let Some(problem) = image_problem(mime, size) {
            return Err(MachineError::bad_request(problem));
        }
        if chunk.is_empty() || offset.checked_add(chunk.len()).is_none_or(|end| end > size) {
            self.close();
            return Err(MachineError::bad_request("Incomplete image chunk."));
        }
        if offset == 0 {
            self.close();
            let prev = RESERVED_IMAGE_UPLOAD_BYTES.fetch_add(size, Ordering::SeqCst);
            if prev + size > 2 * MAX_IMAGE_BYTES {
                RESERVED_IMAGE_UPLOAD_BYTES.fetch_sub(size, Ordering::SeqCst);
                return Err(MachineError::conflict(
                    "Other viewers are uploading images. Try again shortly.",
                ));
            }
            self.upload = Some(PendingImageUpload {
                transfer: transfer.to_owned(),
                mime: mime.to_owned(),
                bytes: vec![0u8; size],
                offset: 0,
                last_activity: Instant::now(),
            });
        }
        let Some(ref mut up) = self.upload else {
            return Err(MachineError::conflict("The image transfer changed. Paste again."));
        };
        if up.transfer != transfer || up.offset != offset || up.mime != mime || up.bytes.len() != size {
            return Err(MachineError::conflict("The image transfer changed. Paste again."));
        }
        up.bytes[offset..offset + chunk.len()].copy_from_slice(chunk);
        up.offset += chunk.len();
        up.last_activity = Instant::now();
        Ok(())
    }

    /// Take the completed upload, validating magic bytes against declared MIME, returning a guard
    /// that releases the memory budget on drop.
    pub fn take_ready(&mut self, transfer: &str) -> MachineResult<(TerminalImage, ImagePasteGuard)> {
        self.expire_if_stale();
        if self.pasting {
            return Err(MachineError::conflict("Wait for the current image paste."));
        }
        let Some(up) = self.upload.take() else {
            return Err(MachineError::conflict(
                "This image is incomplete or expired. Paste it again.",
            ));
        };
        let len = up.bytes.len();
        if up.transfer != transfer || up.offset != len {
            RESERVED_IMAGE_UPLOAD_BYTES.fetch_sub(len, Ordering::SeqCst);
            return Err(MachineError::conflict(
                "This image is incomplete or expired. Paste it again.",
            ));
        }
        let sniffed = sniff_media_type(&up.bytes);
        let mime = match sniffed {
            StoredMediaType::Png if up.mime == "image/png" => ImageMediaType::Png,
            StoredMediaType::Jpeg if up.mime == "image/jpeg" => ImageMediaType::Jpeg,
            StoredMediaType::Gif if up.mime == "image/gif" => ImageMediaType::Gif,
            StoredMediaType::Webp if up.mime == "image/webp" => ImageMediaType::Webp,
            _ => {
                RESERVED_IMAGE_UPLOAD_BYTES.fetch_sub(len, Ordering::SeqCst);
                return Err(MachineError::bad_request(
                    "The image contents do not match its format.",
                ));
            }
        };
        self.pasting = true;
        Ok((TerminalImage { mime, bytes: up.bytes }, ImagePasteGuard { bytes: len }))
    }

    pub fn finish_paste(&mut self) {
        self.pasting = false;
    }
}

impl Drop for TerminalImages {
    fn drop(&mut self) {
        self.close();
    }
}

pub struct ImagePasteGuard {
    bytes: usize,
}

impl Drop for ImagePasteGuard {
    fn drop(&mut self) {
        RESERVED_IMAGE_UPLOAD_BYTES.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

struct PendingFileUpload {
    transfer: String,
    name: String,
    size: u64,
    offset: u64,
    stored: StoredFile,
    last_activity: Instant,
}

/// Streaming per-viewer file upload directly to disk (60 s idle TTL).
pub struct TerminalUploads {
    state: StateDir,
    session_id: String,
    upload: Option<PendingFileUpload>,
}

impl TerminalUploads {
    pub fn new(state: StateDir, session_id: String) -> Self {
        Self { state, session_id, upload: None }
    }

    pub fn close(&mut self) {
        if let Some(up) = self.upload.take() {
            up.stored.abort();
        }
    }

    fn expire_if_stale(&mut self) {
        if let Some(ref up) = self.upload
            && up.last_activity.elapsed() >= Duration::from_secs(60)
        {
            self.close();
        }
    }

    pub fn write(
        &mut self,
        transfer: &str,
        name: &str,
        size: u64,
        offset: u64,
        chunk_b64: &str,
    ) -> MachineResult<()> {
        self.expire_if_stale();
        let expected = (TERMINAL_FILE_CHUNK as u64).min(size.saturating_sub(offset)) as usize;
        let chunk = STANDARD
            .decode(chunk_b64.as_bytes())
            .map_err(|_| MachineError::bad_request("Invalid file chunk."))?;
        if chunk.len() != expected {
            self.close();
            return Err(MachineError::bad_request("Incomplete file chunk."));
        }
        if offset == 0 {
            self.close();
            let stored = StoredFile::create(
                &self.state,
                &self.session_id,
                name,
                SessionFileSource::Uploaded,
            )?;
            self.upload = Some(PendingFileUpload {
                transfer: transfer.to_owned(),
                name: name.to_owned(),
                size,
                offset: 0,
                stored,
                last_activity: Instant::now(),
            });
        }
        let Some(ref mut up) = self.upload else {
            return Err(MachineError::conflict("The upload changed. Upload the file again."));
        };
        if up.transfer != transfer || up.name != name || up.size != size || up.offset != offset {
            return Err(MachineError::conflict("The upload changed. Upload the file again."));
        }
        if let Err(err) = up.stored.write_chunk(&chunk) {
            self.close();
            return Err(err);
        }
        up.offset += chunk.len() as u64;
        up.last_activity = Instant::now();
        Ok(())
    }

    pub async fn commit(&mut self, transfer: &str) -> MachineResult<(SessionFile, String)> {
        self.expire_if_stale();
        let Some(up) = self.upload.take() else {
            return Err(MachineError::conflict(
                "This upload is incomplete or expired. Upload the file again.",
            ));
        };
        if up.transfer != transfer || up.offset != up.size {
            up.stored.abort();
            return Err(MachineError::conflict(
                "This upload is incomplete or expired. Upload the file again.",
            ));
        }
        let file = up.stored.commit().await?;
        let path = content_path(&self.state, &self.session_id, &file)
            .to_string_lossy()
            .into_owned();
        Ok((file, path))
    }

    pub fn cancel(&mut self, transfer: &str) {
        if self.upload.as_ref().is_some_and(|u| u.transfer == transfer) {
            self.close();
        }
    }
}

impl Drop for TerminalUploads {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use outpost_protocol::osc::{parse_inline_image_command, InlineImageCommand};

    fn fake_png_b64(w: u32, h: u32) -> String {
        let mut png = vec![0u8; 24];
        png[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&w.to_be_bytes());
        png[20..24].copy_from_slice(&h.to_be_bytes());
        STANDARD.encode(png)
    }

    fn parse_osc_commands(out: &str) -> Vec<InlineImageCommand> {
        out.split("\x1b]7502;")
            .skip(1)
            .filter_map(|part| part.split('\x07').next())
            .filter_map(parse_inline_image_command)
            .collect()
    }

    #[test]
    fn kitty_rewriter_preserves_crop_and_kitty_delete_scopes() {
        let mut rewriter = InlineImageRewriter::default();
        let mut store = InlineImageStore::default();
        let b64 = fake_png_b64(180, 144);

        // Transmit with vertical crop y=36,h=72.
        let out = rewriter.rewrite(
            &format!("\x1b_Ga=T,f=100,q=2,C=1,c=10,r=4,y=36,h=72,i=7;{b64}\x1b\\"),
            80,
            24,
            &mut store,
            HashSet::new,
        );
        let cmds = parse_osc_commands(&out);
        let stored_id = match cmds.as_slice() {
            [InlineImageCommand::Place(p)] => {
                assert_eq!(p.cols, 10);
                assert_eq!(p.rows, 4);
                assert!(p.fixed);
                assert_eq!(p.crop, Some(InlineImageCrop { y: 36, h: 72 }));
                p.id.clone()
            }
            other => panic!("unexpected commands: {other:?}"),
        };

        // d=a emits Visible removal and retains Kitty ID for a=p with updated crop.
        let del_a = rewriter.rewrite("\x1b_Ga=d,d=a,q=2\x1b\\", 80, 24, &mut store, HashSet::new);
        assert_eq!(
            parse_osc_commands(&del_a),
            vec![InlineImageCommand::Remove(InlineImageRemove::Visible)]
        );
        let re_place = rewriter.rewrite(
            "\x1b_Ga=p,q=2,C=1,i=7,c=10,r=2,y=72,h=72\x1b\\",
            80,
            24,
            &mut store,
            HashSet::new,
        );
        assert_eq!(
            parse_osc_commands(&re_place),
            vec![
                InlineImageCommand::Remove(InlineImageRemove::Id(stored_id.clone())),
                InlineImageCommand::Place(InlineImagePlacement {
                    id: stored_id.clone(),
                    cols: 10,
                    rows: 2,
                    fixed: true,
                    crop: Some(InlineImageCrop { y: 72, h: 72 }),
                }),
            ]
        );

        // Full-height crop y=0,h=144 normalizes to None.
        let full = rewriter.rewrite(
            "\x1b_Ga=p,q=2,C=1,i=7,c=10,r=4,y=0,h=144\x1b\\",
            80,
            24,
            &mut store,
            HashSet::new,
        );
        assert_eq!(
            parse_osc_commands(&full),
            vec![
                InlineImageCommand::Remove(InlineImageRemove::Id(stored_id.clone())),
                InlineImageCommand::Place(InlineImagePlacement {
                    id: stored_id.clone(),
                    cols: 10,
                    rows: 4,
                    fixed: true,
                    crop: None,
                }),
            ]
        );

        // d=A emits Visible removal (preserving scrollback) and forgets Kitty ID so a=p is a no-op.
        let del_big_a =
            rewriter.rewrite("\x1b_Ga=d,d=A,q=2\x1b\\", 80, 24, &mut store, HashSet::new);
        assert_eq!(
            parse_osc_commands(&del_big_a),
            vec![InlineImageCommand::Remove(InlineImageRemove::Visible)]
        );
        let after_big_a = rewriter.rewrite(
            "\x1b_Ga=p,q=2,C=1,i=7,c=10,r=4\x1b\\",
            80,
            24,
            &mut store,
            HashSet::new,
        );
        assert!(parse_osc_commands(&after_big_a).is_empty());

        // d=i removes by ID while retaining Kitty ID; d=I removes by ID and forgets Kitty ID.
        let out2 = rewriter.rewrite(
            &format!("\x1b_Ga=T,f=100,q=2,C=1,c=8,r=3,i=9;{b64}\x1b\\"),
            80,
            24,
            &mut store,
            HashSet::new,
        );
        let stored_id2 = match parse_osc_commands(&out2).as_slice() {
            [InlineImageCommand::Place(p)] => p.id.clone(),
            other => panic!("unexpected commands: {other:?}"),
        };
        let del_i =
            rewriter.rewrite("\x1b_Ga=d,d=i,i=9,q=2\x1b\\", 80, 24, &mut store, HashSet::new);
        assert_eq!(
            parse_osc_commands(&del_i),
            vec![InlineImageCommand::Remove(InlineImageRemove::Id(stored_id2.clone()))]
        );
        let still_there =
            rewriter.rewrite("\x1b_Ga=p,q=2,C=1,i=9,c=8,r=3\x1b\\", 80, 24, &mut store, HashSet::new);
        assert_eq!(parse_osc_commands(&still_there).len(), 2);

        let del_big_i =
            rewriter.rewrite("\x1b_Ga=d,d=I,i=9,q=2\x1b\\", 80, 24, &mut store, HashSet::new);
        assert_eq!(
            parse_osc_commands(&del_big_i),
            vec![InlineImageCommand::Remove(InlineImageRemove::Id(stored_id2))]
        );
        let gone =
            rewriter.rewrite("\x1b_Ga=p,q=2,C=1,i=9,c=8,r=3\x1b\\", 80, 24, &mut store, HashSet::new);
        assert!(parse_osc_commands(&gone).is_empty());
    }
}

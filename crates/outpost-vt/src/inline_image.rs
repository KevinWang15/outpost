//! OSC 7502 inline image placement scanner, grid placement/removal, header inspection,
//! and iTerm2 cell-box sizing.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Hyperlink;
use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::Handler;
use outpost_protocol::files::ImageMediaType;
use outpost_protocol::osc::{
    parse_inline_image_command, parse_tile_uri, tile_uri, InlineImageCommand,
    InlineImagePlacement, InlineImageTile, INLINE_IMAGE_TILE_PREFIX,
};
use std::collections::HashSet;
use std::time::Duration;

const PREFIX: &[u8] = b"\x1b]7502;";
const KITTY_PREFIX: &[u8] = b"\x1b_G";
const MAX_SEQUENCE: usize = 96;
const MAX_KITTY_FRAME: usize = 8192;

/// Cell size (in pixels) assumed when sizing inline images and reported to CSI 14t / 16t queries.
pub const REFERENCE_CELL_WIDTH: u16 = 9;
pub const REFERENCE_CELL_HEIGHT: u16 = 18;

/// Bound in-flight inline image fetches per pane.
pub const MAX_CONCURRENT_LOADS: usize = 2;
/// Bounded automatic retries for transient inline image fetch failures.
pub const MAX_AUTO_RETRIES: u8 = 3;

pub fn retry_delay(failed_attempts: u8) -> Duration {
    let shift = u32::from(failed_attempts.saturating_sub(1).min(4));
    Duration::from_secs(1u64 << shift)
}

#[derive(Debug, PartialEq, Eq)]
pub enum PlacementSegment {
    Bytes(Vec<u8>),
    Place(InlineImagePlacement),
    Remove(Option<String>),
    Kitty(Vec<u8>),
}

/// Splits a byte stream into output, OSC 7502 placements/removals, and Kitty `APC _G` frames
/// across arbitrary chunk boundaries.
#[derive(Default)]
pub struct PlacementScanner {
    pending: Vec<u8>,
}

impl PlacementScanner {
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    pub fn scan(&mut self, bytes: &[u8]) -> Vec<PlacementSegment> {
        let mut input = std::mem::take(&mut self.pending);
        input.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut text = Vec::new();
        let mut i = 0;
        while i < input.len() {
            if input[i] != 0x1b {
                text.push(input[i]);
                i += 1;
                continue;
            }
            let rest = &input[i..];
            if rest.len() < KITTY_PREFIX.len() && KITTY_PREFIX.starts_with(rest) {
                self.pending = rest.to_vec();
                break;
            }
            if let Some(body) = rest.strip_prefix(KITTY_PREFIX) {
                let bounded = &body[..body.len().min(MAX_KITTY_FRAME + 2)];
                if let Some(end) = bounded.windows(2).position(|pair| pair == b"\x1b\\") {
                    if !text.is_empty() {
                        out.push(PlacementSegment::Bytes(std::mem::take(&mut text)));
                    }
                    out.push(PlacementSegment::Kitty(body[..end].to_vec()));
                    i += KITTY_PREFIX.len() + end + 2;
                    continue;
                }
                if body.len() < MAX_KITTY_FRAME + 2 {
                    self.pending = rest.to_vec();
                    break;
                }
            }
            let shared = rest.len().min(PREFIX.len());
            if rest[..shared] != PREFIX[..shared] {
                text.push(input[i]);
                i += 1;
                continue;
            }
            if rest.len() < PREFIX.len() {
                self.pending = rest.to_vec();
                break;
            }
            let body = &rest[PREFIX.len()..];
            let end = body.iter().take(MAX_SEQUENCE).enumerate().find_map(|(n, b)| match b {
                0x07 => Some((n, 1)),
                0x1b if body.get(n + 1) == Some(&b'\\') => Some((n, 2)),
                _ => None,
            });
            match end {
                Some((n, terminator)) => {
                    if !text.is_empty() {
                        out.push(PlacementSegment::Bytes(std::mem::take(&mut text)));
                    }
                    if let Ok(text_body) = std::str::from_utf8(&body[..n])
                        && let Some(cmd) = parse_inline_image_command(text_body)
                    {
                        match cmd {
                            InlineImageCommand::Place(p) => out.push(PlacementSegment::Place(p)),
                            InlineImageCommand::Remove { id } => {
                                out.push(PlacementSegment::Remove(id))
                            }
                        }
                    }
                    i += PREFIX.len() + n + terminator;
                }
                None if body.len() < MAX_SEQUENCE + 2 => {
                    self.pending = rest.to_vec();
                    break;
                }
                None => {
                    text.push(input[i]);
                    i += 1;
                }
            }
        }
        if !text.is_empty() {
            out.push(PlacementSegment::Bytes(text));
        }
        out
    }
}

pub fn is_preview_tile_uri(uri: &str, id: Option<&str>) -> bool {
    uri.strip_prefix(INLINE_IMAGE_TILE_PREFIX).is_some_and(|rest| {
        rest.ends_with("/fixed") && id.is_none_or(|id| rest.split('/').next() == Some(id))
    })
}

/// Apply an OSC 7502 placement to an `alacritty_terminal::Term`.
/// Each covered cell receives an `outpost-image:` hyperlink for its tile row so scrolling,
/// overwriting, and Checkpoint v1 capture/restore preserve inline images naturally.
/// Non-fixed (iTerm2) images advance the cursor to their last row, first column;
/// fixed (Kitty) previews leave the cursor untouched.
pub fn place_image_on_term<E: EventListener>(
    term: &mut Term<E>,
    placement: &InlineImagePlacement,
) {
    let columns = term.columns();
    if columns == 0 || term.screen_lines() == 0 {
        return;
    }
    let left = term.grid().cursor.point.column.0.min(columns - 1);
    let width = usize::from(placement.cols).min(columns - left);
    let top = term.grid().cursor.point.line;
    let rows = if placement.fixed {
        usize::from(placement.rows).min(term.screen_lines().saturating_sub(top.0.max(0) as usize))
    } else {
        usize::from(placement.rows)
    };
    for row in 0..rows {
        let line = if placement.fixed { top + row as i32 } else { term.grid().cursor.point.line };
        let tile = InlineImageTile {
            id: placement.id.clone(),
            row: row as u16,
            left: left as u16,
            cols: placement.cols,
            rows: placement.rows,
            fixed: placement.fixed,
        };
        let uri = tile_uri(&tile);
        // Colon-free hyperlink ID so OSC 8 `id=...` round-trips identically through vte & xterm.js.
        let link_id = if placement.fixed {
            format!("outpost-image-{}-{row}-{left}-fixed", placement.id)
        } else {
            format!("outpost-image-{}-{row}-{left}", placement.id)
        };
        let link = Hyperlink::new(Some(link_id), uri);
        for x in left..left + width {
            term.grid_mut()[line][Column(x)].set_hyperlink(Some(link.clone()));
        }
        if !placement.fixed && row + 1 < rows {
            term.linefeed();
        }
    }
    if !placement.fixed {
        let cursor = &mut term.grid_mut().cursor;
        cursor.point.column = Column(left);
        cursor.input_needs_wrap = false;
    }
}

/// Remove fixed (Kitty) preview tiles from the active screen, preserving underlying text & styling.
pub fn remove_images_from_term<E: EventListener>(term: &mut Term<E>, id: Option<&str>) {
    let columns = term.columns();
    for row in 0..term.screen_lines() {
        let line = &mut term.grid_mut()[Line(row as i32)];
        for col in 0..columns {
            let cell = &mut line[Column(col)];
            if cell.hyperlink().is_some_and(|link| is_preview_tile_uri(link.uri(), id)) {
                cell.set_hyperlink(None);
            }
        }
    }
}

/// Scan both active and inactive grids (including scrollback) for every `outpost-image:` ID
/// still referenced by at least one cell. Used by the machine's `InlineImageStore` to evict
/// off-screen images first.
pub fn referenced_image_ids<E>(term: &Term<E>) -> HashSet<String> {
    let mut ids = HashSet::new();
    let scan_grid = |grid: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>,
                     ids: &mut HashSet<String>| {
        let cols = grid.columns();
        let history = grid.history_size() as i32;
        let rows = grid.screen_lines() as i32;
        for line in -history..rows {
            let row = &grid[Line(line)];
            for col in 0..cols {
                if let Some(link) = row[Column(col)].hyperlink()
                    && link.uri().starts_with(INLINE_IMAGE_TILE_PREFIX)
                    && let Some(tile) = parse_tile_uri(link.uri())
                {
                    ids.insert(tile.id);
                }
            }
        }
    };
    scan_grid(term.grid(), &mut ids);
    scan_grid(term.inactive_grid(), &mut ids);
    ids
}

/// Image media type and pixel dimensions parsed directly from header bytes (PNG, GIF, WebP, JPEG).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageHeader {
    pub mime: ImageMediaType,
    pub width: u32,
    pub height: u32,
}

pub fn image_header(bytes: &[u8]) -> Option<ImageHeader> {
    let at = |i: usize| bytes.get(i).copied().unwrap_or(0);
    let be16 = |i: usize| u32::from(u16::from_be_bytes([at(i), at(i + 1)]));
    let le16 = |i: usize| u32::from(u16::from_le_bytes([at(i), at(i + 1)]));
    let be32 = |i: usize| u32::from_be_bytes([at(i), at(i + 1), at(i + 2), at(i + 3)]);
    let sized = |mime, width, height| {
        (width > 0 && height > 0).then_some(ImageHeader { mime, width, height })
    };

    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG") && &bytes[12..16] == b"IHDR" {
        return sized(ImageMediaType::Png, be32(16), be32(20));
    }
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return sized(ImageMediaType::Gif, le16(6), le16(8));
    }
    if bytes.len() >= 30 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return match &bytes[12..16] {
            b"VP8 " => sized(ImageMediaType::Webp, le16(26) & 0x3fff, le16(28) & 0x3fff),
            b"VP8L" => {
                let bits = u32::from_le_bytes([at(21), at(22), at(23), at(24)]);
                sized(ImageMediaType::Webp, (bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            b"VP8X" => {
                let w = u32::from_le_bytes([at(24), at(25), at(26), 0]) + 1;
                let h = u32::from_le_bytes([at(27), at(28), at(29), 0]) + 1;
                sized(ImageMediaType::Webp, w, h)
            }
            _ => None,
        };
    }
    if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        let mut idx = 2usize;
        while idx + 9 < bytes.len() {
            if at(idx) != 0xff {
                return None;
            }
            let marker = at(idx + 1);
            if marker == 0xff {
                idx += 1;
                continue;
            }
            if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                return sized(ImageMediaType::Jpeg, be16(idx + 7), be16(idx + 5));
            }
            if marker == 0xd8 || (0xd0..=0xd7).contains(&marker) {
                idx += 2;
                continue;
            }
            let seg_len = be16(idx + 2) as usize;
            if seg_len < 2 {
                return None;
            }
            idx = idx.checked_add(2 + seg_len)?;
        }
    }
    None
}

fn parse_iterm_length(spec: Option<&str>, cells: u16, cell_px: u16) -> Result<Option<f64>, ()> {
    let Some(spec) = spec else {
        return Ok(None);
    };
    if spec == "auto" {
        return Ok(None);
    }
    let (digits, unit) = if let Some(d) = spec.strip_suffix("px") {
        (d, "px")
    } else if let Some(d) = spec.strip_suffix('%') {
        (d, "%")
    } else {
        (spec, "")
    };
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let value: f64 = digits.parse().map_err(|_| ())?;
    let px = match unit {
        "px" => value,
        "%" => f64::from(cells) * f64::from(cell_px) * value / 100.0,
        _ => value * f64::from(cell_px),
    };
    Ok(Some(px))
}

/// Compute cell dimensions for an iTerm2 inline image bounded by screen `(cols, rows)`.
pub fn image_box(
    width_spec: Option<&str>,
    height_spec: Option<&str>,
    preserve_aspect_ratio: Option<&str>,
    img_w: u32,
    img_h: u32,
    screen_cols: u16,
    screen_rows: u16,
) -> Option<(u16, u16)> {
    if img_w == 0 || img_h == 0 || screen_cols == 0 || screen_rows == 0 {
        return None;
    }
    let w_opt = parse_iterm_length(width_spec, screen_cols, REFERENCE_CELL_WIDTH).ok()?;
    let h_opt = parse_iterm_length(height_spec, screen_rows, REFERENCE_CELL_HEIGHT).ok()?;
    if w_opt == Some(0.0) || h_opt == Some(0.0) {
        return None;
    }
    let keep = preserve_aspect_ratio != Some("0");
    let iw = f64::from(img_w);
    let ih = f64::from(img_h);
    let (mut w, mut h) = match (w_opt, h_opt) {
        (None, None) => (iw, ih),
        (Some(w), None) => (w, if keep { w * ih / iw } else { ih }),
        (None, Some(h)) => (if keep { h * iw / ih } else { iw }, h),
        (Some(w), Some(h)) => {
            if keep {
                let scale = (w / iw).min(h / ih);
                (iw * scale, ih * scale)
            } else {
                (w, h)
            }
        }
    };
    let max_w = f64::from(screen_cols) * f64::from(REFERENCE_CELL_WIDTH);
    let max_h = f64::from(screen_rows) * f64::from(REFERENCE_CELL_HEIGHT);
    if w > max_w {
        h = h * max_w / w;
        w = max_w;
    }
    if h > max_h {
        w = w * max_h / h;
        h = max_h;
    }
    let to_cells = |px: f64, cell_px: u16, limit: u16| -> u16 {
        let c = (px / f64::from(cell_px) - 1e-6).ceil();
        (c.max(1.0) as u16).min(limit)
    };
    Some((
        to_cells(w, REFERENCE_CELL_WIDTH, screen_cols),
        to_cells(h, REFERENCE_CELL_HEIGHT, screen_rows),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;

    struct Size(usize, usize);
    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }

    #[test]
    fn scanner_handles_osc_7502_and_kitty_across_byte_chunks() {
        let id = "a".repeat(32);
        let stream = format!(
            "hi\x1b]7502;{id};6;3\x07mid\x1b]7502;remove;{id}\x1b\\\x1b_Ga=d,d=A\x1b\\end"
        );
        let mut scanner = PlacementScanner::default();
        let mut segs = Vec::new();
        for b in stream.as_bytes() {
            segs.extend(scanner.scan(&[*b]));
        }
        // Coalesce adjacent Bytes segments.
        let mut merged = Vec::new();
        for seg in segs {
            match (merged.last_mut(), seg) {
                (Some(PlacementSegment::Bytes(prev)), PlacementSegment::Bytes(next)) => {
                    prev.extend_from_slice(&next);
                }
                (_, s) => merged.push(s),
            }
        }
        assert_eq!(
            merged,
            vec![
                PlacementSegment::Bytes(b"hi".to_vec()),
                PlacementSegment::Place(InlineImagePlacement {
                    id: id.clone(),
                    cols: 6,
                    rows: 3,
                    fixed: false
                }),
                PlacementSegment::Bytes(b"mid".to_vec()),
                PlacementSegment::Remove(Some(id)),
                PlacementSegment::Kitty(b"a=d,d=A".to_vec()),
                PlacementSegment::Bytes(b"end".to_vec()),
            ]
        );
    }

    #[test]
    fn place_and_remove_images_on_term_and_scan_references() {
        let mut term = Term::new(Config::default(), &Size(20, 8), VoidListener);
        let id1 = "a".repeat(32);
        let id2 = "b".repeat(32);
        place_image_on_term(
            &mut term,
            &InlineImagePlacement { id: id1.clone(), cols: 4, rows: 2, fixed: false },
        );
        assert_eq!(term.grid().cursor.point.line, Line(1));
        assert_eq!(term.grid().cursor.point.column, Column(0));

        place_image_on_term(
            &mut term,
            &InlineImagePlacement { id: id2.clone(), cols: 3, rows: 2, fixed: true },
        );
        // Fixed placement preserves cursor.
        assert_eq!(term.grid().cursor.point.line, Line(1));
        assert_eq!(term.grid().cursor.point.column, Column(0));

        let refs = referenced_image_ids(&term);
        assert!(refs.contains(&id1));
        assert!(refs.contains(&id2));

        remove_images_from_term(&mut term, Some(&id2));
        let refs_after = referenced_image_ids(&term);
        assert!(refs_after.contains(&id1));
        assert!(!refs_after.contains(&id2));
    }

    #[test]
    fn parses_png_header_and_computes_image_box() {
        let mut png = vec![0u8; 24];
        png[0..4].copy_from_slice(b"\x89PNG");
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&180u32.to_be_bytes());
        png[20..24].copy_from_slice(&90u32.to_be_bytes());
        let hdr = image_header(&png).unwrap();
        assert_eq!(hdr, ImageHeader { mime: ImageMediaType::Png, width: 180, height: 90 });
        assert_eq!(image_box(None, None, None, 180, 90, 80, 24), Some((20, 5)));
        assert_eq!(image_box(Some("10"), Some("auto"), None, 180, 90, 80, 24), Some((10, 3)));
    }
}

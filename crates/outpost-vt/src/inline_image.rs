//! OSC 7502 inline image placement scanner, grid placement/removal, header inspection,
//! and iTerm2 cell-box sizing.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::{Color, Handler, NamedColor};
use outpost_protocol::files::ImageMediaType;
use outpost_protocol::osc::{
    parse_inline_image_command, parse_tile_uri, tile_uri, InlineImageCommand, InlineImageCrop,
    InlineImagePlacement, InlineImageRemove, InlineImageTile, INLINE_IMAGE_TILE_PREFIX,
    MAX_INLINE_IMAGE_ROWS,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const PREFIX: &[u8] = b"\x1b]7502;";
const KITTY_PREFIX: &[u8] = b"\x1b_G";
const MAX_SEQUENCE: usize = 128;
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
    Remove(InlineImageRemove),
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
                            InlineImageCommand::Remove(remove) => {
                                out.push(PlacementSegment::Remove(remove))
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
    uri.starts_with(INLINE_IMAGE_TILE_PREFIX)
        && parse_tile_uri(uri)
            .is_some_and(|tile| tile.fixed && id.is_none_or(|want| tile.id == want))
}

/// A contiguous horizontal span of one image tile on a visible viewport row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageTileRun {
    pub row: usize,
    pub tile: InlineImageTile,
    pub start: usize,
    pub end: usize,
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
            crop: placement.crop,
        };
        let uri = tile_uri(&tile);
        // Colon-free hyperlink ID so OSC 8 `id=...` round-trips identically through vte & xterm.js.
        let link_id = match (placement.fixed, placement.crop) {
            (true, Some(crop)) => {
                format!("outpost-image-{}-{row}-{left}-fixed-{}-{}", placement.id, crop.y, crop.h)
            }
            (true, None) => format!("outpost-image-{}-{row}-{left}-fixed", placement.id),
            (false, _) => format!("outpost-image-{}-{row}-{left}", placement.id),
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

/// Remove fixed (Kitty) preview tiles according to Kitty deletion scope:
/// - `Visible` (`d=a`/`d=A`): active screen plus any scrollback anchor extending onto the active
///   screen, leaving older scrollback history intact.
/// - `Id(id)` (`d=i`/`d=I`): matching fixed placements across active screen and full scrollback.
pub fn remove_images_from_term<E: EventListener>(term: &mut Term<E>, remove: &InlineImageRemove) {
    let columns = term.columns();
    let screen_lines = term.screen_lines() as i32;
    let history = term.grid().history_size() as i32;
    let start_line = match remove {
        InlineImageRemove::Visible => -(history.min(i32::from(MAX_INLINE_IMAGE_ROWS - 1))),
        InlineImageRemove::Id(_) => -history,
    };
    let target_id = match remove {
        InlineImageRemove::Id(id) => Some(id.as_str()),
        InlineImageRemove::Visible => None,
    };
    for line_idx in start_line..screen_lines {
        let line = &mut term.grid_mut()[Line(line_idx)];
        for col in 0..columns {
            let cell = &mut line[Column(col)];
            let clear = cell
                .hyperlink()
                .filter(|link| link.uri().starts_with(INLINE_IMAGE_TILE_PREFIX))
                .and_then(|link| parse_tile_uri(link.uri()))
                .is_some_and(|tile| {
                    if !tile.fixed || target_id.is_some_and(|want| tile.id != want) {
                        return false;
                    }
                    if line_idx >= 0 || !matches!(remove, InlineImageRemove::Visible) {
                        return true;
                    }
                    let bottom_excl = line_idx + i32::from(tile.rows) - i32::from(tile.row);
                    bottom_excl > 0
                });
            if clear {
                cell.set_hyperlink(None);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FixedPlacementKey {
    id: String,
    anchor_line: i32,
    left: u16,
    cols: u16,
    rows: u16,
    crop: Option<InlineImageCrop>,
}

#[derive(Clone, Debug)]
struct FixedProjection {
    key: FixedPlacementKey,
    min_tile_row: u16,
}

fn cell_blank_for_projection(cell: &Cell) -> bool {
    (cell.c == ' ' || cell.c == '\t' || cell.c == '\0')
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell.flags.intersects(
            Flags::INVERSE
                | Flags::WIDE_CHAR_SPACER
                | Flags::LEADING_WIDE_CHAR_SPACER
                | Flags::ALL_UNDERLINES
                | Flags::STRIKEOUT,
        )
        && cell.extra.as_ref().is_none_or(|_| {
            cell.zerowidth().is_none_or(<[char]>::is_empty) && cell.hyperlink().is_none()
        })
}

fn collect_fixed_projections<E>(
    term: &Term<E>,
    scan_start: i32,
    scan_end_excl: i32,
    min_bottom_excl: i32,
) -> Vec<FixedProjection> {
    let grid = term.grid();
    let columns = term.columns();
    let mut map: HashMap<FixedPlacementKey, u16> = HashMap::new();
    for line_idx in scan_start..scan_end_excl {
        let line = &grid[Line(line_idx)];
        let mut last: Option<(String, Option<InlineImageTile>)> = None;
        for col in 0..columns {
            let cell = &line[Column(col)];
            if cell.extra.is_none() {
                continue;
            }
            let Some(link) = cell.hyperlink() else {
                continue;
            };
            if !link.uri().starts_with(INLINE_IMAGE_TILE_PREFIX) {
                continue;
            }
            if last.as_ref().is_none_or(|(uri, _)| uri != link.uri()) {
                last = Some((link.uri().to_owned(), parse_tile_uri(link.uri())));
            }
            let Some(tile) = last.as_ref().and_then(|(_, parsed)| parsed.as_ref()) else {
                continue;
            };
            if !tile.fixed {
                continue;
            }
            let anchor_line = line_idx - i32::from(tile.row);
            if anchor_line + i32::from(tile.rows) <= min_bottom_excl {
                continue;
            }
            let key = FixedPlacementKey {
                id: tile.id.clone(),
                anchor_line,
                left: tile.left,
                cols: tile.cols,
                rows: tile.rows,
                crop: tile.crop,
            };
            map.entry(key)
                .and_modify(|min_row| *min_row = (*min_row).min(tile.row))
                .or_insert(tile.row);
        }
    }
    let mut projections: Vec<FixedProjection> = map
        .into_iter()
        .map(|(key, min_tile_row)| FixedProjection { key, min_tile_row })
        .collect();
    // Prefer the lowest (most recent) anchor if two fixed placements ever overlap on blank cells.
    projections.sort_by(|a, b| {
        b.key
            .anchor_line
            .cmp(&a.key.anchor_line)
            .then_with(|| b.key.left.cmp(&a.key.left))
    });
    projections
}

/// Collect visible inline image tile runs for the current viewport (including scrollback).
/// Fixed (Kitty) placements extend downward from their topmost surviving tile row across blank
/// default cells so line-clear (`EL 2K`) redraws and bottom-edge placements scrolled into view
/// keep rendering intact without ever covering non-blank text or colored overlays.
pub fn visible_image_runs<E>(term: &Term<E>) -> Vec<ImageTileRun> {
    let grid = term.grid();
    let columns = term.columns();
    let screen_lines = term.screen_lines();
    if columns == 0 || screen_lines == 0 {
        return Vec::new();
    }
    let offset = grid.display_offset() as i32;
    let history = grid.history_size() as i32;
    let view_top = -offset;
    let view_bottom_excl = screen_lines as i32 - offset;
    let scan_start = (view_top - i32::from(MAX_INLINE_IMAGE_ROWS - 1)).max(-history);
    let projections = collect_fixed_projections(term, scan_start, view_bottom_excl, view_top);

    let mut runs: Vec<ImageTileRun> = Vec::new();
    for row in 0..screen_lines {
        let line_idx = row as i32 - offset;
        let line = &grid[Line(line_idx)];
        let row_projs: Vec<&FixedProjection> = projections
            .iter()
            .filter(|proj| {
                let first_line = proj.key.anchor_line + i32::from(proj.min_tile_row);
                let end_line = proj.key.anchor_line + i32::from(proj.key.rows);
                line_idx >= first_line && line_idx < end_line
            })
            .collect();
        let mut last: Option<(String, Option<InlineImageTile>)> = None;
        for col in 0..columns {
            let cell = &line[Column(col)];
            let explicit = if cell.extra.is_some() {
                cell.hyperlink()
                    .filter(|link| link.uri().starts_with(INLINE_IMAGE_TILE_PREFIX))
                    .and_then(|link| {
                        if last.as_ref().is_none_or(|(uri, _)| uri != link.uri()) {
                            last = Some((link.uri().to_owned(), parse_tile_uri(link.uri())));
                        }
                        last.as_ref().and_then(|(_, tile)| tile.clone())
                    })
            } else {
                None
            };
            let tile = explicit.or_else(|| {
                if row_projs.is_empty() || !cell_blank_for_projection(cell) {
                    return None;
                }
                let col_u16 = col as u16;
                row_projs.iter().find_map(|proj| {
                    let left = proj.key.left;
                    let right = left.saturating_add(proj.key.cols);
                    (col_u16 >= left && col_u16 < right).then(|| InlineImageTile {
                        id: proj.key.id.clone(),
                        row: (line_idx - proj.key.anchor_line) as u16,
                        left,
                        cols: proj.key.cols,
                        rows: proj.key.rows,
                        fixed: true,
                        crop: proj.key.crop,
                    })
                })
            });
            let Some(tile) = tile else { continue };
            match runs.last_mut() {
                Some(prev) if prev.row == row && prev.tile == tile && prev.end == col => {
                    prev.end = col + 1;
                }
                _ => runs.push(ImageTileRun { row, tile, start: col, end: col + 1 }),
            }
        }
    }
    runs
}

/// Resolve the inline image tile displayed at grid position `(line, col)` (including projected
/// fixed Kitty rows and scrollback).
pub fn image_tile_at<E>(term: &Term<E>, line: Line, col: usize) -> Option<InlineImageTile> {
    let grid = term.grid();
    let columns = term.columns();
    let history = grid.history_size() as i32;
    let screen_lines = term.screen_lines() as i32;
    if col >= columns || line.0 < -history || line.0 >= screen_lines {
        return None;
    }
    let cell = &grid[line][Column(col)];
    if let Some(tile) = cell
        .hyperlink()
        .filter(|link| link.uri().starts_with(INLINE_IMAGE_TILE_PREFIX))
        .and_then(|link| parse_tile_uri(link.uri()))
    {
        return Some(tile);
    }
    if !cell_blank_for_projection(cell) {
        return None;
    }
    let scan_start = (line.0 - i32::from(MAX_INLINE_IMAGE_ROWS - 1)).max(-history);
    let projections = collect_fixed_projections(term, scan_start, line.0 + 1, line.0);
    let col_u16 = col as u16;
    projections.into_iter().find_map(|proj| {
        let first_line = proj.key.anchor_line + i32::from(proj.min_tile_row);
        let end_line = proj.key.anchor_line + i32::from(proj.key.rows);
        let left = proj.key.left;
        let right = left.saturating_add(proj.key.cols);
        (line.0 >= first_line && line.0 < end_line && col_u16 >= left && col_u16 < right).then(
            || InlineImageTile {
                id: proj.key.id,
                row: (line.0 - proj.key.anchor_line) as u16,
                left,
                cols: proj.key.cols,
                rows: proj.key.rows,
                fixed: true,
                crop: proj.key.crop,
            },
        )
    })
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
                    fixed: false,
                    crop: None,
                }),
                PlacementSegment::Bytes(b"mid".to_vec()),
                PlacementSegment::Remove(InlineImageRemove::Id(id)),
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
            &InlineImagePlacement { id: id1.clone(), cols: 4, rows: 2, fixed: false, crop: None },
        );
        assert_eq!(term.grid().cursor.point.line, Line(1));
        assert_eq!(term.grid().cursor.point.column, Column(0));

        place_image_on_term(
            &mut term,
            &InlineImagePlacement { id: id2.clone(), cols: 3, rows: 2, fixed: true, crop: None },
        );
        // Fixed placement preserves cursor.
        assert_eq!(term.grid().cursor.point.line, Line(1));
        assert_eq!(term.grid().cursor.point.column, Column(0));

        let refs = referenced_image_ids(&term);
        assert!(refs.contains(&id1));
        assert!(refs.contains(&id2));

        remove_images_from_term(&mut term, &InlineImageRemove::Id(id2.clone()));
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

    #[test]
    fn kimi_bottom_edge_scroll_and_el2k_projects_full_fixed_image() {
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Config::default(), &Size(24, 8), VoidListener);
        let mut parser: Processor = Processor::new();
        let id = "1".repeat(32);

        // Move to row 6 (0-based), col 2 — only 2 rows fit before screen bottom,
        // matching Kimi TuiMainScreen when getKittyImageReservedRows() returns 1.
        parser.advance(&mut term, b"\x1b[7;3H");
        place_image_on_term(
            &mut term,
            &InlineImagePlacement { id: id.clone(), cols: 10, rows: 6, fixed: true, crop: None },
        );
        // Subsequent lines scroll the bottom 4 rows into view and run EL 2K + indented spaces.
        for _ in 0..5 {
            parser.advance(&mut term, b"\r\n\x1b[2K  \x1b[0m");
        }

        let runs = visible_image_runs(&term);
        assert_eq!(runs.len(), 6, "all 6 rows must render without black bottom half: {runs:?}");
        for (i, run) in runs.iter().enumerate() {
            assert_eq!(run.tile.id, id);
            assert_eq!(run.tile.row, i as u16);
            assert_eq!(run.tile.left, 2);
            assert_eq!(run.tile.cols, 10);
            assert_eq!(run.tile.rows, 6);
            assert_eq!(run.start, 2);
            assert_eq!(run.end, 12);
            assert_eq!(image_tile_at(&term, Line(run.row as i32), 5), Some(run.tile.clone()));
        }
    }

    #[test]
    fn fixed_image_stays_visible_in_scrollback_and_uses_top_lookback() {
        use alacritty_terminal::grid::Scroll;
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Config::default(), &Size(24, 8), VoidListener);
        let mut parser: Processor = Processor::new();
        let id = "2".repeat(32);

        parser.advance(&mut term, b"\x1b[1;1H");
        place_image_on_term(
            &mut term,
            &InlineImagePlacement { id: id.clone(), cols: 8, rows: 5, fixed: true, crop: None },
        );
        // Clear lower rows with EL 2K, then push the entire placement into scrollback.
        for _ in 0..4 {
            parser.advance(&mut term, b"\r\n\x1b[2K");
        }
        for _ in 0..10 {
            parser.advance(&mut term, b"\r\nline");
        }

        // Scroll up so the full image is in scrollback viewport.
        term.scroll_display(Scroll::Delta(7));
        let full_runs = visible_image_runs(&term);
        assert_eq!(full_runs.len(), 5, "all 5 rows should show in scrollback: {full_runs:?}");

        // Scroll down 2 lines so rows 0..2 are above the viewport top; rows 2..5 must still project.
        term.scroll_display(Scroll::Delta(-2));
        let partial_runs = visible_image_runs(&term);
        let tile_rows: Vec<u16> = partial_runs.iter().map(|r| r.tile.row).collect();
        assert_eq!(tile_rows, vec![2, 3, 4], "lookback must project visible bottom slice");
    }

    #[test]
    fn projection_never_covers_text_or_colored_overlays() {
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Config::default(), &Size(24, 8), VoidListener);
        let mut parser: Processor = Processor::new();
        let id = "3".repeat(32);

        parser.advance(&mut term, b"\x1b[1;1H");
        place_image_on_term(
            &mut term,
            &InlineImagePlacement { id: id.clone(), cols: 10, rows: 4, fixed: true, crop: None },
        );
        // Clear rows 1..3 with EL 2K, write text at row 1 cols 2..6, and a blue overlay at row 2 cols 4..7.
        parser.advance(&mut term, b"\x1b[2;1H\x1b[2K  TEXT");
        parser.advance(&mut term, b"\x1b[3;1H\x1b[2K    \x1b[44m   \x1b[0m");
        parser.advance(&mut term, b"\x1b[4;1H\x1b[2K");

        let runs = visible_image_runs(&term);
        let row1: Vec<(usize, usize)> =
            runs.iter().filter(|r| r.row == 1).map(|r| (r.start, r.end)).collect();
        assert_eq!(row1, vec![(0, 2), (6, 10)], "text cells must remain uncovered");
        assert_eq!(image_tile_at(&term, Line(1), 3), None);

        let row2: Vec<(usize, usize)> =
            runs.iter().filter(|r| r.row == 2).map(|r| (r.start, r.end)).collect();
        assert_eq!(row2, vec![(0, 4), (7, 10)], "non-default bg overlay must remain uncovered");
        assert_eq!(image_tile_at(&term, Line(2), 5), None);

        let row3: Vec<(usize, usize)> =
            runs.iter().filter(|r| r.row == 3).map(|r| (r.start, r.end)).collect();
        assert_eq!(row3, vec![(0, 10)]);
    }

    #[test]
    fn remove_visible_and_remove_id_match_kitty_scrollback_scopes() {
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Config::default(), &Size(24, 6), VoidListener);
        let mut parser: Processor = Processor::new();
        let old_id = "a".repeat(32);
        let overlap_id = "b".repeat(32);

        // Place old_id and scroll it completely into scrollback.
        parser.advance(&mut term, b"\x1b[1;1H");
        place_image_on_term(
            &mut term,
            &InlineImagePlacement {
                id: old_id.clone(),
                cols: 6,
                rows: 2,
                fixed: true,
                crop: None,
            },
        );
        for _ in 0..8 {
            parser.advance(&mut term, b"\r\n");
        }

        // Place overlap_id near top of active screen, clear lower rows, and scroll 1 line so row 0
        // sits at Line(-1) while its 4 rows extend onto active screen Lines(0..3).
        parser.advance(&mut term, b"\x1b[1;1H");
        place_image_on_term(
            &mut term,
            &InlineImagePlacement {
                id: overlap_id.clone(),
                cols: 6,
                rows: 4,
                fixed: true,
                crop: None,
            },
        );
        for r in 2..=4 {
            parser.advance(&mut term, format!("\x1b[{r};1H\x1b[2K").as_bytes());
        }
        parser.advance(&mut term, b"\x1b[6;1H\r\n");
        assert!(!visible_image_runs(&term).is_empty(), "overlapping scrollback anchor projects");

        // d=a / d=A removes visible & overlapping placements while preserving deeper scrollback.
        remove_images_from_term(&mut term, &InlineImageRemove::Visible);
        assert!(visible_image_runs(&term).is_empty());
        let refs = referenced_image_ids(&term);
        assert!(!refs.contains(&overlap_id));
        assert!(refs.contains(&old_id), "older scrollback image must survive Visible removal");

        // d=i / d=I removes matching placements in scrollback too.
        remove_images_from_term(&mut term, &InlineImageRemove::Id(old_id.clone()));
        assert!(!referenced_image_ids(&term).contains(&old_id));
    }
}

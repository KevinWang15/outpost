//! Inline images in Outpost sessions (see `shared/inlineImages.ts`).
//!
//! The machine turns a program's iTerm2 image into a placement,
//! `ESC ] 7502 ; ID ; COLUMNS ; ROWS (BEL | ST)`. The pane applies it to the grid as
//! the machine did: each covered cell links to its tile with an `outpost-image:`
//! URI. Kitty previews keep the cursor in place and can be removed. Painting draws the tiles
//! the visible cells still carry, so scrolling, overwriting and restored screens
//! need nothing more. Image bytes come from the session by ID.

use gpui::RenderImage;
use image::{Frame, ImageFormat};
use std::{collections::HashMap, sync::Arc, time::Duration};

const PREFIX: &[u8] = b"\x1b]7502;";
const KITTY_PREFIX: &[u8] = b"\x1b_G";
/// A placement is short: an ID and two numbers.
const MAX_SEQUENCE: usize = 96;
// Kitty sends image data in chunks of at most 4096 base64 bytes.
const MAX_KITTY_FRAME: usize = 8192;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;
/// Bound in-flight inline image fetches per pane, matching the web viewer and
/// staying well below the server's concurrent transfer limit.
pub const MAX_CONCURRENT_LOADS: usize = 2;
/// Bounded automatic retries for transient inline image fetch failures.
pub const MAX_AUTO_RETRIES: u8 = 3;

pub fn retry_delay(failed_attempts: u8) -> Duration {
    let shift = u32::from(failed_attempts.saturating_sub(1).min(4));
    Duration::from_secs(1u64 << shift)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub id: String,
    pub cols: usize,
    pub rows: usize,
    pub fixed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Segment {
    Bytes(Vec<u8>),
    Place(Placement),
    Remove(Option<String>),
    Kitty(Vec<u8>),
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn cells(text: &str) -> Option<usize> {
    (!text.is_empty() && text.len() <= 3 && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
        .filter(|n| *n > 0)
}

pub fn parse_placement(body: &str) -> Option<Placement> {
    let (body, fixed) = body.strip_suffix(";fixed").map_or((body, false), |s| (s, true));
    let mut parts = body.split(';');
    let (id, cols, rows) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || !valid_id(id) {
        return None;
    }
    Some(Placement {
        id: id.to_owned(),
        cols: cells(cols)?,
        rows: cells(rows)?,
        fixed,
    })
}

fn parse_command(body: &str) -> Option<Segment> {
    if body == "remove" {
        return Some(Segment::Remove(None));
    }
    if let Some(id) = body.strip_prefix("remove;") {
        return valid_id(id).then(|| Segment::Remove(Some(id.to_owned())));
    }
    parse_placement(body).map(Segment::Place)
}

/// Splits a byte stream into output and placements, across chunk boundaries.
#[derive(Default)]
pub struct PlacementScanner {
    pending: Vec<u8>,
}

impl PlacementScanner {
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    pub fn scan(&mut self, bytes: &[u8]) -> Vec<Segment> {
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
                        out.push(Segment::Bytes(std::mem::take(&mut text)));
                    }
                    out.push(Segment::Kitty(body[..end].to_vec()));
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
            // Find the terminator within a placement's length.
            let body = &rest[PREFIX.len()..];
            let end = body
                .iter()
                .take(MAX_SEQUENCE)
                .enumerate()
                .find_map(|(n, b)| match b {
                    0x07 => Some((n, 1)),
                    0x1b if body.get(n + 1) == Some(&b'\\') => Some((n, 2)),
                    _ => None,
                });
            match end {
                Some((n, terminator)) => {
                    if !text.is_empty() {
                        out.push(Segment::Bytes(std::mem::take(&mut text)));
                    }
                    if let Some(command) = std::str::from_utf8(&body[..n]).ok().and_then(parse_command) {
                        out.push(command);
                    }
                    i += PREFIX.len() + n + terminator;
                }
                None if body.len() < MAX_SEQUENCE + 2 => {
                    self.pending = rest.to_vec();
                    break;
                }
                None => {
                    // Not a placement after all: pass it on as output.
                    text.push(input[i]);
                    i += 1;
                }
            }
        }
        if !text.is_empty() {
            out.push(Segment::Bytes(text));
        }
        out
    }
}

/// One row of a placed image, as the link its cells carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tile {
    pub id: String,
    pub row: usize,
    pub left: usize,
    pub cols: usize,
    pub rows: usize,
    pub fixed: bool,
}

pub const TILE_SCHEME: &str = "outpost-image:";

pub fn tile_uri(id: &str, row: usize, left: usize, cols: usize, rows: usize, fixed: bool) -> String {
    let suffix = if fixed { "/fixed" } else { "" };
    format!("{TILE_SCHEME}{id}/{row}/{left}/{cols}/{rows}{suffix}")
}

pub fn is_preview(uri: &str, id: Option<&str>) -> bool {
    uri.strip_prefix(TILE_SCHEME).is_some_and(|rest| {
        rest.ends_with("/fixed") && id.is_none_or(|id| rest.split('/').next() == Some(id))
    })
}

pub fn parse_tile(uri: &str) -> Option<Tile> {
    let rest = uri.strip_prefix(TILE_SCHEME)?;
    let (rest, fixed) = rest.strip_suffix("/fixed").map_or((rest, false), |s| (s, true));
    let mut parts = rest.split('/');
    let id = parts.next()?;
    let mut number = || -> Option<usize> {
        let text = parts.next()?;
        (!text.is_empty() && text.len() <= 3 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let (row, left, cols, rows) = (number()?, number()?, number()?, number()?);
    if parts.next().is_some() || !valid_id(id) || cols == 0 || row >= rows {
        return None;
    }
    Some(Tile {
        id: id.to_owned(),
        row,
        left,
        cols,
        rows,
        fixed,
    })
}

pub enum Loaded {
    Loading {
        generation: u64,
        attempts: u8,
    },
    Ready {
        image: Arc<RenderImage>,
        /// The original bytes, for the image viewer.
        original: Arc<gpui::Image>,
        width: f32,
        height: f32,
    },
    /// Transient failure awaiting backoff (`waiting = true`) or ready to fetch again.
    Retry {
        attempts: u8,
        waiting: bool,
    },
    Failed {
        permanent: bool,
    },
}

/// A click on an inline image: open it in the image viewer.
pub struct OpenInlineImage {
    pub id: String,
    pub image: Arc<gpui::Image>,
    /// Width and height in pixels.
    pub size: (u32, u32),
}

#[derive(Default)]
pub struct InlineImages {
    pub images: HashMap<String, Loaded>,
    pub scanner: PlacementScanner,
    /// Monotonic generation bumped on reset and reconnect so stale fetches or
    /// backoff timers from an earlier connection cannot overwrite current state.
    pub generation: u64,
    /// Whether this pane has shown an image since it was reset; until then
    /// painting skips looking for tiles.
    pub seen: bool,
}

/// Decode an image's bytes into the BGRA frame GPUI paints, keeping the
/// original for the viewer.
pub fn load(mime: &str, bytes: Vec<u8>) -> anyhow::Result<Loaded> {
    let (image, width, height) = decode(mime, &bytes)?;
    let format = gpui::ImageFormat::from_mime_type(mime)
        .ok_or_else(|| anyhow::anyhow!("Unsupported image type."))?;
    Ok(Loaded::Ready {
        image,
        original: Arc::new(gpui::Image::from_bytes(format, bytes)),
        width,
        height,
    })
}

/// Decode an image's bytes into the BGRA frame GPUI paints.
pub fn decode(mime: &str, bytes: &[u8]) -> anyhow::Result<(Arc<RenderImage>, f32, f32)> {
    let format = ImageFormat::from_mime_type(mime)
        .ok_or_else(|| anyhow::anyhow!("Unsupported image type."))?;
    let reader = || image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let (width, height) = reader().into_dimensions()?;
    anyhow::ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "Image is too large."
    );
    let mut pixels = reader().decode()?.into_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok((
        Arc::new(RenderImage::new([Frame::new(pixels)])),
        width as f32,
        height as f32,
    ))
}

/// Where an image sits in its cells: scaled to fit, keeping its shape, at the top left.
pub fn fit(width: f32, height: f32, box_width: f32, box_height: f32) -> (f32, f32) {
    let scale = (box_width / width).min(box_height / height);
    (width * scale, height * scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn placements_are_found_across_chunks_and_others_pass_through() {
        let stream = format!("a\x1b]7502;{ID};10;3\x07b\x1b]0;title\x07c\x1b]7502;{ID};2;1;fixed\x1b\\\x1b]7502;remove;{ID}\x07");
        let expected = vec![
            Segment::Bytes(b"a".to_vec()),
            Segment::Place(Placement {
                id: ID.into(),
                cols: 10,
                rows: 3,
                fixed: false,
            }),
            Segment::Bytes(b"b\x1b]0;title\x07c".to_vec()),
            Segment::Place(Placement {
                id: ID.into(),
                cols: 2,
                rows: 1,
                fixed: true,
            }),
            Segment::Remove(Some(ID.into())),
        ];
        let bytes = stream.as_bytes();
        for split in 0..=bytes.len() {
            let mut scanner = PlacementScanner::default();
            let mut out = scanner.scan(&bytes[..split]);
            out.extend(scanner.scan(&bytes[split..]));
            // Join adjacent output so every split compares alike.
            let mut joined: Vec<Segment> = Vec::new();
            for segment in out {
                match (joined.last_mut(), segment) {
                    (Some(Segment::Bytes(last)), Segment::Bytes(more)) => last.extend(more),
                    (_, segment) => joined.push(segment),
                }
            }
            assert_eq!(joined, expected, "split at {split}");
        }
        // An invalid placement is dropped; an unterminated one is output again.
        let mut scanner = PlacementScanner::default();
        assert_eq!(
            scanner.scan(b"\x1b]7502;nope;1;1\x07x"),
            vec![Segment::Bytes(b"x".to_vec())]
        );
        let long = format!("\x1b]7502;{}", "9".repeat(200));
        let out = scanner.scan(long.as_bytes());
        assert_eq!(out, vec![Segment::Bytes(long.into_bytes())]);
    }

    #[test]
    fn kitty_graphics_frames_are_found_across_chunks() {
        let frame = b"a=T,t=d,f=100,i=9,c=6,r=3,C=1;YWJj";
        let mut bytes = b"\x1b_G".to_vec();
        bytes.extend_from_slice(frame);
        bytes.extend_from_slice(b"\x1b\\");
        for split in 0..=bytes.len() {
            let mut scanner = PlacementScanner::default();
            let mut segments = scanner.scan(&bytes[..split]);
            segments.extend(scanner.scan(&bytes[split..]));
            assert_eq!(segments, vec![Segment::Kitty(frame.to_vec())]);
        }
    }

    #[test]
    fn tile_uris_round_trip_and_reject_others() {
        let uri = tile_uri(ID, 2, 4, 10, 3, true);
        assert_eq!(
            parse_tile(&uri),
            Some(Tile {
                id: ID.into(),
                row: 2,
                left: 4,
                cols: 10,
                rows: 3,
                fixed: true,
            })
        );
        assert_eq!(parse_tile(&tile_uri(ID, 3, 4, 10, 3, false)), None);
        assert_eq!(parse_tile("https://example.com"), None);
        assert_eq!(parse_tile(&format!("{TILE_SCHEME}{ID}/0/0/1/1/9")), None);
    }

    #[test]
    fn images_decode_to_bgra_and_fit_their_cells() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 2, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let (image, width, height) = decode("image/png", png.get_ref()).unwrap();
        assert_eq!((width, height), (4., 2.));
        assert_eq!(&image.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
        assert!(decode("image/svg+xml", b"<svg/>").is_err());
        assert_eq!(fit(400., 200., 90., 90.), (90., 45.));
    }

    #[test]
    fn retry_delay_backs_off_exponentially_and_caps() {
        assert_eq!(retry_delay(1), Duration::from_secs(1));
        assert_eq!(retry_delay(2), Duration::from_secs(2));
        assert_eq!(retry_delay(3), Duration::from_secs(4));
        assert_eq!(retry_delay(10), Duration::from_secs(16));
    }
}

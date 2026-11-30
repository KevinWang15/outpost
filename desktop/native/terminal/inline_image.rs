//! Inline images in Outpost sessions (see `shared/inlineImages.ts`).
//!
//! The machine turns a program's iTerm2 image into a placement,
//! `ESC ] 7502 ; ID ; COLUMNS ; ROWS (BEL | ST)`. The pane applies it to the grid as
//! the machine did: each covered cell links to its tile with an `outpost-image:`
//! URI, and the cursor moves to the image's last row. Painting draws the tiles
//! the visible cells still carry, so scrolling, overwriting and restored screens
//! need nothing more. Image bytes come from the session by ID.

use gpui::RenderImage;
use image::{Frame, ImageFormat};
use std::{collections::HashMap, sync::Arc};

const PREFIX: &[u8] = b"\x1b]7502;";
/// A placement is short: an ID and two numbers.
const MAX_SEQUENCE: usize = 96;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub id: String,
    pub cols: usize,
    pub rows: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Segment {
    Bytes(Vec<u8>),
    Place(Placement),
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
    let mut parts = body.split(';');
    let (id, cols, rows) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || !valid_id(id) {
        return None;
    }
    Some(Placement {
        id: id.to_owned(),
        cols: cells(cols)?,
        rows: cells(rows)?,
    })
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
                    if let Some(placement) = std::str::from_utf8(&body[..n])
                        .ok()
                        .and_then(parse_placement)
                    {
                        out.push(Segment::Place(placement));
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
}

pub const TILE_SCHEME: &str = "outpost-image:";

pub fn tile_uri(id: &str, row: usize, left: usize, cols: usize, rows: usize) -> String {
    format!("{TILE_SCHEME}{id}/{row}/{left}/{cols}/{rows}")
}

pub fn parse_tile(uri: &str) -> Option<Tile> {
    let rest = uri.strip_prefix(TILE_SCHEME)?;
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
    })
}

pub enum Loaded {
    Loading,
    Ready {
        image: Arc<RenderImage>,
        /// The original bytes, for the image viewer.
        original: Arc<gpui::Image>,
        width: f32,
        height: f32,
    },
    Failed,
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
        let stream = format!("a\x1b]7502;{ID};10;3\x07b\x1b]0;title\x07c\x1b]7502;{ID};2;1\x1b\\");
        let expected = vec![
            Segment::Bytes(b"a".to_vec()),
            Segment::Place(Placement {
                id: ID.into(),
                cols: 10,
                rows: 3,
            }),
            Segment::Bytes(b"b\x1b]0;title\x07c".to_vec()),
            Segment::Place(Placement {
                id: ID.into(),
                cols: 2,
                rows: 1,
            }),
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
    fn tile_uris_round_trip_and_reject_others() {
        let uri = tile_uri(ID, 2, 4, 10, 3);
        assert_eq!(
            parse_tile(&uri),
            Some(Tile {
                id: ID.into(),
                row: 2,
                left: 4,
                cols: 10,
                rows: 3
            })
        );
        assert_eq!(parse_tile(&tile_uri(ID, 3, 4, 10, 3)), None);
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
}

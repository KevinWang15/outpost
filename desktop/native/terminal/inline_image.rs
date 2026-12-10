//! Inline images in Outpost sessions — GPUI RenderImage decoding & cache over `outpost-vt`.

use gpui::RenderImage;
use image::{Frame, ImageFormat};
use std::{collections::HashMap, sync::Arc};

pub use outpost_protocol::osc::{
    INLINE_IMAGE_TILE_PREFIX as TILE_SCHEME, InlineImagePlacement as Placement,
    InlineImageRemove as Remove,
};
pub use outpost_vt::inline_image::{
    ImageTileRun, MAX_AUTO_RETRIES, MAX_CONCURRENT_LOADS, PlacementScanner,
    PlacementSegment as Segment, image_tile_at, place_image_on_term, remove_images_from_term,
    retry_delay, visible_image_runs,
};

const MAX_PIXELS: u64 = 64 * 1024 * 1024;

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
    let (w, h) = outpost_protocol::osc::fit_image(
        f64::from(width),
        f64::from(height),
        f64::from(box_width),
        f64::from(box_height),
    );
    (w as f32, h as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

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

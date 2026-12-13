//! Inline images in Outpost sessions — GPUI RenderImage decoding & cache over `outpost-vt`.

use gpui::RenderImage;
#[cfg(test)]
use image::ImageFormat;
pub use outpost_terminal_view::paint::{decode, fit};
use std::{collections::HashMap, sync::Arc};

pub use outpost_protocol::osc::INLINE_IMAGE_TILE_PREFIX as TILE_SCHEME;
pub use outpost_vt::inline_image::{
    MAX_AUTO_RETRIES, MAX_CONCURRENT_LOADS, image_tile_at, retry_delay,
};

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
    /// Monotonic generation bumped on reset and reconnect so stale fetches or
    /// backoff timers from an earlier connection cannot overwrite current state.
    pub generation: u64,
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

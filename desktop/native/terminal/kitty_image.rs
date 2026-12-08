//! Direct PNG placements used by terminal image previews (delegated to `outpost-vt`).

use super::inline_image::{self, Loaded};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Cursor;

pub(super) use outpost_vt::kitty_image::{
    KittyImages, KittyPosition as Position, MAX_KITTY_PIXELS as MAX_PIXELS,
};

pub(super) type Images = KittyImages<Loaded>;

pub(super) fn load(encoded: Vec<u8>) -> anyhow::Result<Loaded> {
    let bytes = STANDARD.decode(encoded)?;
    let (width, height) =
        image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Png)
            .into_dimensions()?;
    anyhow::ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "Preview is too large."
    );
    inline_image::load("image/png", bytes)
}

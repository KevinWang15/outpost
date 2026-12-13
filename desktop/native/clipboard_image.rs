use crate::prefs::ImagePasteQuality;
use anyhow::{Context, Result, ensure};
use gpui::{ClipboardEntry, ClipboardItem, ImageFormat};
use image::{DynamicImage, ImageDecoder, ImageReader};
use outpost_protocol::files::MAX_IMAGE_BYTES;
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
};

const OPTIMIZE_FROM: usize = 2 << 20;
const LARGE_IMAGE: usize = 8 << 20;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;
// Uncompressed clipboard bitmaps can be considerably larger than their PNG.
const MAX_BITMAP: usize = 128 << 20;

pub enum Source {
    Bytes(ImageFormat, Vec<u8>),
    File(ImageFormat, PathBuf),
}

#[cfg(target_os = "macos")]
const MAC_IMAGE_TYPES: [(&str, ImageFormat); 5] = [
    ("public.png", ImageFormat::Png),
    ("public.jpeg", ImageFormat::Jpeg),
    ("com.compuserve.gif", ImageFormat::Gif),
    ("org.webmproject.webp", ImageFormat::Webp),
    ("public.tiff", ImageFormat::Tiff),
];

#[cfg(target_os = "macos")]
fn system_pasteboard_matches(item: &ClipboardItem) -> bool {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    let board = NSPasteboard::generalPasteboard();
    item.entries().is_empty()
        || (item.text().is_some()
            && board
                .stringForType(&NSString::from_str("public.utf8-plain-text"))
                .map(|value| value.to_string())
                == item.text())
}

fn is_supported_format(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::Gif
            | ImageFormat::Webp
            | ImageFormat::Tiff
            | ImageFormat::Bmp
    )
}

fn format_for_path(path: &Path) -> Option<ImageFormat> {
    let ext = path.extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::Webp),
        "bmp" => Some(ImageFormat::Bmp),
        "tif" | "tiff" => Some(ImageFormat::Tiff),
        _ => None,
    }
}

/// Cheaply detects whether `item` contains a pasteable raster image without reading files or
/// decoding bitmaps.
pub fn has_image(item: &ClipboardItem) -> bool {
    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(image) if is_supported_format(image.format) => return true,
            ClipboardEntry::ExternalPaths(paths) => {
                if let [path] = paths.0.as_slice()
                    && format_for_path(path).is_some()
                    && path.is_file()
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSPasteboard;
        use objc2_foundation::NSString;
        let board = NSPasteboard::generalPasteboard();
        system_pasteboard_matches(item)
            && MAC_IMAGE_TYPES.iter().any(|(uti, _)| {
                board
                    .types()
                    .is_some_and(|types| types.containsObject(&NSString::from_str(uti)))
            })
    }
    #[cfg(not(target_os = "macos"))]
    false
}

/// Capture the pasteboard on the UI thread. Disk I/O and codecs run on a worker.
pub fn capture(item: &mut ClipboardItem) -> Result<Option<Source>> {
    for entry in &mut item.entries {
        match entry {
            ClipboardEntry::Image(image) => {
                return Ok(Some(Source::Bytes(
                    image.format,
                    std::mem::take(&mut image.bytes),
                )));
            }
            ClipboardEntry::ExternalPaths(paths) => {
                let [path] = paths.0.as_slice() else {
                    return Ok(None);
                };
                return Ok(format_for_path(path).map(|format| Source::File(format, path.clone())));
            }
            _ => {}
        }
    }
    // GPUI can choose text when AppKit also offers an image.
    #[cfg(target_os = "macos")]
    if system_pasteboard_matches(item) {
        use objc2_app_kit::NSPasteboard;
        use objc2_foundation::NSString;
        let board = NSPasteboard::generalPasteboard();
        for (uti, format) in MAC_IMAGE_TYPES {
            if let Some(data) = board.dataForType(&NSString::from_str(uti)) {
                ensure!(data.length() <= MAX_BITMAP, "Clipboard image is too large.");
                return Ok(Some(Source::Bytes(format, data.to_vec())));
            }
        }
    }
    Ok(None)
}

impl Source {
    /// Small encoded images can be forwarded immediately without touching a codec.
    pub fn needs_worker(&self) -> bool {
        !matches!(self, Self::Bytes(
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::Webp, bytes
        ) if bytes.len() < OPTIMIZE_FROM)
    }

    pub fn prepare(
        self,
        quality: ImagePasteQuality,
        remote: bool,
    ) -> Result<(&'static str, Vec<u8>)> {
        let (format, bytes) = match self {
            Self::Bytes(format, bytes) => (format, bytes),
            Self::File(format, path) => {
                ensure!(path.is_file(), "The copied image must be a regular file.");
                let mut bytes = Vec::new();
                std::fs::File::open(path)?
                    .take(MAX_BITMAP as u64 + 1)
                    .read_to_end(&mut bytes)?;
                (format, bytes)
            }
        };
        normalize(format, bytes, quality, remote)
    }
}

fn decode(format: image::ImageFormat, bytes: &[u8]) -> Result<DynamicImage> {
    let mut decoder = ImageReader::with_format(Cursor::new(bytes), format).into_decoder()?;
    let (w, h) = decoder.dimensions();
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS,
        "Clipboard image dimensions are too large."
    );
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn encode_webp(image: &DynamicImage, lossless: bool) -> Option<Vec<u8>> {
    let (w, h) = (image.width(), image.height());
    if w > 16383 || h > 16383 {
        return None;
    }
    let mut config = webp::WebPConfig::new().ok()?;
    config.lossless = i32::from(lossless);
    config.exact = 1; // Keep hidden RGB values in transparent pixels.
    config.method = 2;
    config.quality = if lossless { 30. } else { 88. };
    let rgba;
    let encoder = match image {
        DynamicImage::ImageRgb8(rgb) => webp::Encoder::from_rgb(rgb, w, h),
        DynamicImage::ImageRgba8(rgba) => webp::Encoder::from_rgba(rgba, w, h),
        _ => {
            rgba = image.to_rgba8();
            webp::Encoder::from_rgba(&rgba, w, h)
        }
    };
    encoder
        .encode_advanced(&config)
        .ok()
        .map(|data| data.to_vec())
}

fn normalize(
    format: ImageFormat,
    mut bytes: Vec<u8>,
    quality: ImagePasteQuality,
    remote: bool,
) -> Result<(&'static str, Vec<u8>)> {
    ensure!(
        is_supported_format(format),
        "Paste a PNG, JPEG, GIF, WebP, TIFF or BMP image."
    );
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_BITMAP,
        "Clipboard image must be between 1 byte and 128 MiB."
    );
    let mut mime = format.mime_type();
    let mut bitmap = None;
    if matches!(format, ImageFormat::Bmp | ImageFormat::Tiff) {
        let codec = if format == ImageFormat::Bmp {
            image::ImageFormat::Bmp
        } else {
            image::ImageFormat::Tiff
        };
        let image = decode(codec, &bytes).context("Could not decode clipboard image")?;
        bytes.clear();
        image.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)?;
        mime = "image/png";
        bitmap = Some(image);
    }
    if quality == ImagePasteQuality::Original || bytes.len() < OPTIMIZE_FROM {
        ensure!(
            bytes.len() <= MAX_IMAGE_BYTES,
            "The original exceeds 16 MiB. Choose Auto to paste a smaller copy."
        );
        return Ok((mime, bytes));
    }

    let oversized = bytes.len() > MAX_IMAGE_BYTES;
    let bandwidth = quality == ImagePasteQuality::Bandwidth;
    let photo = format == ImageFormat::Jpeg && remote && bytes.len() >= LARGE_IMAGE;
    // Avoid a lossy generation for in-limit photos by default. Never flatten animations.
    if !oversized
        && !bandwidth
        && !photo
        && (mime != "image/png" || (!remote && bytes.len() >= LARGE_IMAGE))
    {
        return Ok((mime, bytes));
    }
    let animated = match format {
        ImageFormat::Gif => true,
        ImageFormat::Png => image::codecs::png::PngDecoder::new(Cursor::new(&bytes))?.is_apng()?,
        ImageFormat::Webp => {
            image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes))?.has_animation()
        }
        _ => false,
    };
    if animated {
        ensure!(
            !oversized,
            "Paste a GIF or animated image of 16 MiB or less."
        );
        return Ok((mime, bytes));
    }
    let mut image = match bitmap {
        Some(image) => image,
        None => decode(image::ImageFormat::from_mime_type(mime).unwrap(), &bytes)?,
    };
    // Try full-resolution, pixel-exact compression first for screenshots.
    if mime == "image/png"
        && image.color().bits_per_pixel() <= 8 * u16::from(image.color().channel_count())
        && let Some(encoded) = encode_webp(&image, true)
        && encoded.len() < bytes.len()
    {
        bytes = encoded;
        mime = "image/webp";
    }
    if bytes.len() <= MAX_IMAGE_BYTES && !photo && (!bandwidth || bytes.len() < OPTIMIZE_FROM) {
        return Ok((mime, bytes));
    }
    loop {
        if let Some(encoded) = encode_webp(&image, false)
            && encoded.len() < bytes.len()
        {
            bytes = encoded;
            mime = "image/webp";
        }
        if bytes.len() <= MAX_IMAGE_BYTES {
            return Ok((mime, bytes));
        }
        let longest = image.width().max(image.height());
        ensure!(longest > 1, "Could not reduce the image to 16 MiB.");
        let edge = (longest * 3 / 4).min(16383);
        image = image.resize(edge, edge, image::imageops::FilterType::Triangle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiff_pastes_as_png_with_the_same_pixels() {
        let original = image::RgbaImage::from_pixel(11, 7, image::Rgba([12, 34, 56, 255]));
        let mut tiff = Cursor::new(Vec::new());
        original
            .write_to(&mut tiff, image::ImageFormat::Tiff)
            .unwrap();
        let (mime, png) = normalize(
            ImageFormat::Tiff,
            tiff.into_inner(),
            ImagePasteQuality::Auto,
            false,
        )
        .unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(image::load_from_memory(&png).unwrap().to_rgba8(), original);
    }

    fn padded_png(length: usize) -> (image::RgbaImage, Vec<u8>) {
        let pixels = image::RgbaImage::from_fn(128, 128, |x, y| {
            image::Rgba([x as u8, y as u8, 24, (x + y) as u8])
        });
        let mut data = Vec::new();
        pixels
            .write_to(&mut Cursor::new(&mut data), image::ImageFormat::Png)
            .unwrap();
        data.resize(length, 0);
        (pixels, data)
    }

    #[test]
    fn auto_keeps_small_images_and_losslessly_reduces_large_screenshots() {
        let (_, small) = padded_png(OPTIMIZE_FROM - 1);
        assert_eq!(
            normalize(
                ImageFormat::Png,
                small.clone(),
                ImagePasteQuality::Auto,
                true
            )
            .unwrap()
            .1,
            small
        );
        let (pixels, large) = padded_png(OPTIMIZE_FROM);
        let original = normalize(
            ImageFormat::Png,
            large.clone(),
            ImagePasteQuality::Original,
            true,
        )
        .unwrap();
        assert_eq!(original.1, large);
        let (mime, encoded) =
            normalize(ImageFormat::Png, large, ImagePasteQuality::Auto, true).unwrap();
        assert_eq!(mime, "image/webp");
        assert!(encoded.len() < OPTIMIZE_FROM);
        assert_eq!(
            image::load_from_memory(&encoded).unwrap().to_rgba8(),
            pixels
        );
    }

    #[test]
    fn oversized_paste_fits_without_changing_the_source_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("screenshot.png");
        let (pixels, data) = padded_png(MAX_IMAGE_BYTES + 1);
        std::fs::write(&path, &data).unwrap();
        let source = || Source::File(ImageFormat::Png, path.clone());
        assert!(
            source()
                .prepare(ImagePasteQuality::Original, false)
                .is_err()
        );
        let (_, compressed) = source().prepare(ImagePasteQuality::Auto, false).unwrap();
        assert!(compressed.len() <= MAX_IMAGE_BYTES);
        assert_eq!(
            image::load_from_memory(&compressed).unwrap().to_rgba8(),
            pixels
        );
        assert_eq!(std::fs::read(path).unwrap(), data);
    }

    #[test]
    fn bandwidth_mode_preserves_photo_dimensions_and_skips_gifs() {
        let pixels = image::RgbImage::from_pixel(50, 32, image::Rgb([14, 70, 210]));
        let mut data = Vec::new();
        pixels
            .write_to(&mut Cursor::new(&mut data), image::ImageFormat::Jpeg)
            .unwrap();
        data.resize(LARGE_IMAGE, 0);
        for (quality, remote, expected) in [
            (ImagePasteQuality::Auto, false, "image/jpeg"),
            (ImagePasteQuality::Auto, true, "image/webp"),
            (ImagePasteQuality::Bandwidth, false, "image/webp"),
        ] {
            let (mime, bytes) =
                normalize(ImageFormat::Jpeg, data.clone(), quality, remote).unwrap();
            assert_eq!(mime, expected);
            assert_eq!(
                image::load_from_memory(&bytes)
                    .unwrap()
                    .to_rgb8()
                    .dimensions(),
                pixels.dimensions()
            );
        }
        let gif = vec![1; OPTIMIZE_FROM];
        assert_eq!(
            normalize(
                ImageFormat::Gif,
                gif.clone(),
                ImagePasteQuality::Bandwidth,
                false
            )
            .unwrap()
            .1,
            gif
        );
    }

    #[test]
    fn has_image_detects_raster_images_without_decoding() {
        assert!(!has_image(&ClipboardItem::new_string("hello".into())));

        let png = gpui::Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
        assert!(has_image(&ClipboardItem::new_image(&png)));

        let svg = gpui::Image::from_bytes(ImageFormat::Svg, b"<svg/>".to_vec());
        assert!(!has_image(&ClipboardItem::new_image(&svg)));

        let dir = tempfile::tempdir().unwrap();
        let img_file = dir.path().join("clip.png");
        std::fs::write(&img_file, b"not-even-decoded").unwrap();
        let txt_file = dir.path().join("notes.txt");
        std::fs::write(&txt_file, b"text").unwrap();

        let single_img = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                vec![img_file.clone()].into(),
            ))],
        };
        assert!(has_image(&single_img));

        let two_files = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                vec![img_file, txt_file.clone()].into(),
            ))],
        };
        assert!(!has_image(&two_files));

        let single_txt = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                vec![txt_file].into(),
            ))],
        };
        assert!(!has_image(&single_txt));
    }
}

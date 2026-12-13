use anyhow::Result;
#[cfg(target_os = "macos")]
use anyhow::ensure;
use gpui::{ClipboardEntry, ClipboardItem, ImageFormat};
#[cfg(target_os = "macos")]
use outpost_native_ui::image_paste::MAX_BITMAP;
use outpost_native_ui::image_paste::{Source, is_supported_format};
use std::path::Path;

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

#[cfg(test)]
mod tests {
    use super::*;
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

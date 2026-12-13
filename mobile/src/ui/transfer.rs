//! A transfer only owns its private staging directory until the pane or OS
//! picker finishes. Never infer an upload path from a remote filename.
use super::{connection::CLIENT, *};
use crate::live::Transfer;
use outpost_client::{ServiceError, error::Result};
use outpost_native_ui::image_paste::{ImagePasteQuality, Source};
use outpost_protocol::files::{SessionFile, is_valid_session_file_name, sniff_media_type};
use std::{io::Read, path::PathBuf};
use tempfile::TempDir;

fn stage(platform: PlatformHooks) -> Result<TempDir> {
    let base =
        (platform.storage)().ok_or_else(|| ServiceError::new("Device storage is unavailable."))?;
    Ok(tempfile::Builder::new()
        .prefix("outpost-")
        .tempdir_in(base)?)
}
fn file_path(dir: &TempDir, name: &str) -> Result<PathBuf> {
    if !is_valid_session_file_name(name) {
        return Err(ServiceError::new("Invalid file name."));
    }
    Ok(dir.path().join(name))
}
fn paste(path: PathBuf, quality: ImagePasteQuality) -> Result<Transfer> {
    let mut head = [0; 12];
    let n = std::fs::File::open(&path)?.read(&mut head)?;
    let format = ImageFormat::from_mime_type(sniff_media_type(&head[..n]).as_str())
        .ok_or_else(|| ServiceError::new("Copy a PNG, JPEG, GIF or WebP image first."))?;
    let (mime, data) = Source::File(format, path).prepare(quality, true)?;
    Ok(Transfer::Paste(mime, data))
}

impl Phone {
    pub(super) fn pick(&mut self, op: Document, save: Option<SessionFile>, cx: &mut Context<Self>) {
        let Some(platform) = self.platform else {
            return;
        };
        let Some(show) = platform.document else {
            return;
        };
        if self.files.transferring() {
            return;
        }
        let dir = match stage(platform) {
            Ok(d) => d,
            Err(e) => {
                self.notice = Some(e.message);
                cx.notify();
                return;
            }
        };
        self.notice = None;
        let generation = self.files.generation;
        let quality = self.preferences.quality;
        let picker = (op != Document::Export)
            .then(|| show(op, dir.path().to_string_lossy().into_owned(), cx));
        self.files.progress = Some(
            match op {
                Document::Export => "Downloading…",
                Document::Import => "Choosing a file…",
                Document::Clipboard => "Preparing image… ",
            }
            .into(),
        );
        self.files.task = Some(cx.spawn(async move |this, cx| {
            let transfer = async {
                let (request, path) = if let Some(picker) = picker {
                    let Some(name) = picker.await.map_err(ServiceError::new)? else {
                        return Ok(false);
                    };
                    let path = file_path(&dir, &name)?;
                    let request = if op == Document::Clipboard {
                        cx.background_executor()
                            .spawn(async move { paste(path, quality) })
                            .await?
                    } else {
                        Transfer::Upload(path.to_string_lossy().into_owned())
                    };
                    (request, None)
                } else {
                    let file = save.ok_or_else(|| ServiceError::new("Choose a file."))?;
                    let path = file_path(&dir, &file.name)?.to_string_lossy().into_owned();
                    (Transfer::Save(file, path.clone()), Some(path))
                };
                let work = this.update(cx, |s, cx| {
                    if s.files.generation != generation {
                        return Err(ServiceError::new(
                            "The connection changed. Choose the file again.",
                        ));
                    }
                    if op != Document::Export {
                        s.files.progress = Some("Uploading…".into());
                    }
                    cx.notify();
                    let live = s
                        .live
                        .as_ref()
                        .ok_or_else(|| ServiceError::new("Reconnect first."))?;
                    live.transfer(request)
                })??;
                CLIENT
                    .spawn(work)
                    .await
                    .map_err(|_| ServiceError::new("File transfer interrupted."))??;
                if let Some(path) = path {
                    if !std::path::Path::new(&path).is_file() {
                        return Err(ServiceError::new("Download interrupted."));
                    }
                    let export = cx.update(|cx| show(Document::Export, path, cx));
                    return Ok(export.await.map_err(ServiceError::new)?.is_some());
                }
                Ok(true)
            };
            let result: Result<bool> = transfer.await;
            drop(dir);
            let _ = this.update(cx, |s, cx| {
                s.files.task = None;
                s.files.progress = None;
                s.files.cancellable = false;
                match result {
                    Ok(true) if op != Document::Export => {
                        s.page = Page::Terminal;
                        s.notice = None;
                    }
                    Ok(_) => {}
                    Err(e) => s.notice = Some(e.message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{ImagePasteQuality, Transfer, file_path, paste};

    #[test]
    fn image_paste_detects_staged_bytes_without_a_file_extension() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_path(&dir, "clipboard").unwrap();
        let png = include_bytes!("../../../public/apple-touch-icon.png");
        std::fs::write(&path, png).unwrap();
        let Transfer::Paste(mime, bytes) = paste(path, ImagePasteQuality::Original).unwrap() else {
            panic!("Expected clipboard image transfer");
        };
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, png.as_slice());
    }

    #[test]
    fn staging_rejects_paths_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        for path in ["", ".", "..", "../x", "a/b", "/etc/a", "a\\b", "a\nb"] {
            assert!(file_path(&dir, path).is_err());
        }
        let p = file_path(&dir, "你好.png").unwrap();
        std::fs::write(&p, b"plain text").unwrap();
        assert!(paste(p.clone(), ImagePasteQuality::Auto).is_err());
        drop(dir);
        assert!(!p.exists());
    }
}

//! Browser file handles take the place of native paths. Keep the file in JS
//! and copy only the current protocol chunk across the WASM boundary.
use crate::{ServiceError, error::Result};
use js_sys::{Array, Uint8Array};
use send_wrapper::SendWrapper;
use std::{
    cell::RefCell,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::io::AsyncWrite;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, File, HtmlAnchorElement, Url};

thread_local! {
    static PICKED: RefCell<Option<(String, File)>> = const { RefCell::new(None) };
}

/// The phone allows one picker at a time. A cancelled choice can never be
/// consumed by a subsequent upload.
pub fn select(file: File) -> String {
    let id = crate::auth::random_uuid();
    PICKED.set(Some((id.clone(), file)));
    id
}

pub(crate) struct Source {
    pub name: String,
    pub size: u64,
    file: SendWrapper<File>,
}

impl Source {
    pub async fn open(id: &str) -> Result<Self> {
        let (_, file) = PICKED
            .take()
            .filter(|(key, _)| key == id)
            .ok_or_else(|| ServiceError::new("Choose the file again."))?;
        Ok(Self { name: file.name(), size: file.size() as u64, file: SendWrapper::new(file) })
    }

    pub async fn chunk(&self, offset: u64, length: usize) -> Result<Vec<u8>> {
        SendWrapper::new(async {
            let failed = |_| ServiceError::new("Unable to read the selected file.");
            let blob = self
                .file
                .slice_with_f64_and_f64(offset as f64, offset as f64 + length as f64)
                .map_err(failed)?;
            let data = JsFuture::from(blob.array_buffer()).await.map_err(failed)?;
            let bytes = Uint8Array::new(&data);
            if bytes.length() as usize != length {
                return Err(ServiceError::new("The selected file changed."));
            }
            Ok(bytes.to_vec())
        })
        .await
    }
}

/// Save an in-memory file through the same browser path as a streamed transfer.
pub fn save_bytes(name: &str, data: &[u8]) -> Result<()> {
    let file = Download::new();
    file.0.push(&Uint8Array::from(data));
    file.save(name)
}

pub(crate) struct Download(SendWrapper<Array>);
impl Download {
    pub fn new() -> Self {
        Self(SendWrapper::new(Array::new()))
    }

    pub fn save(self, name: &str) -> Result<()> {
        let failed = || ServiceError::new("Unable to start the download.");
        let anchor: HtmlAnchorElement = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|doc| doc.create_element("a").ok())
            .ok_or_else(failed)?
            .unchecked_into();
        let blob = Blob::new_with_u8_array_sequence(&self.0).map_err(|_| failed())?;
        let url = Url::create_object_url_with_blob(&blob).map_err(|_| failed())?;
        anchor.set_download(name);
        anchor.set_href(&url);
        anchor.click();
        wasm_bindgen_futures::spawn_local(async move {
            crate::runtime::sleep(Duration::from_secs(30)).await;
            let _ = Url::revoke_object_url(&url);
        });
        Ok(())
    }
}

impl AsyncWrite for Download {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.0.push(&Uint8Array::from(buf));
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

pub async fn read_image(id: &str, limit: usize) -> Result<Vec<u8>> {
    let file = Source::open(id).await?;
    if file.size > limit as u64 {
        return Err(ServiceError::new("The clipboard image is too large."));
    }
    file.chunk(0, file.size as usize).await
}

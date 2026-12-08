//! 100% native macOS clipboard using `objc2-app-kit` `NSPasteboardItemDataProvider`.
//! Eliminates `osascript` and JXA completely.

use super::ensure_png;
use crate::error::{MachineError, MachineResult};
use crate::inline_images::TerminalImage;
use crate::state::StateDir;
use image::ImageFormat;
use objc2::rc::Retained;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass, ProtocolType};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardItemDataProvider};
use objc2_foundation::{NSArray, NSData, NSDate, NSObject, NSObjectProtocol, NSRunLoop, NSString};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct ProviderIvars {
    png: Vec<u8>,
    tiff: Vec<u8>,
    was_read: Arc<AtomicBool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = ProviderIvars]
    struct OutpostImageProvider;

    unsafe impl NSObjectProtocol for OutpostImageProvider {}

    unsafe impl NSPasteboardItemDataProvider for OutpostImageProvider {
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide_data(
            &self,
            _pasteboard: Option<&NSPasteboard>,
            item: &NSPasteboardItem,
            r#type: &NSString,
        ) {
            let ivars = self.ivars();
            let bytes = if r#type.to_string() == "public.png" {
                &ivars.png
            } else {
                &ivars.tiff
            };
            let data = NSData::with_bytes(bytes);
            if item.setData_forType(&data, r#type) {
                ivars.was_read.store(true, Ordering::SeqCst);
            }
        }
    }
);

impl OutpostImageProvider {
    fn new(png: Vec<u8>, tiff: Vec<u8>, was_read: Arc<AtomicBool>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ProviderIvars { png, tiff, was_read });
        unsafe { msg_send![super(this), init] }
    }
}

fn encode_tiff_from_png(png: &[u8]) -> MachineResult<Vec<u8>> {
    let img = image::ImageReader::with_format(Cursor::new(png), ImageFormat::Png)
        .decode()
        .map_err(|_| MachineError::bad_request("Could not decode the clipboard image."))?;
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Tiff)
        .map_err(|_| MachineError::internal("Could not encode TIFF clipboard image."))?;
    Ok(out.into_inner())
}

pub struct MacClipboard {
    state: StateDir,
    closed: Arc<AtomicBool>,
}

impl MacClipboard {
    pub fn new(state: StateDir) -> Self {
        Self { state, closed: Arc::new(AtomicBool::new(false)) }
    }

    pub async fn paste(
        &self,
        image: &TerminalImage,
        send_key: Box<dyn FnOnce() -> MachineResult<()> + Send>,
    ) -> MachineResult<bool> {
        let _lock = self.state.lock("system-clipboard", Duration::from_secs(0)).await?;
        let img_clone = image.clone();
        let closed = self.closed.clone();

        tokio::task::spawn_blocking(move || {
            let png = ensure_png(&img_clone)?;
            let tiff = encode_tiff_from_png(&png)?;
            let was_read = Arc::new(AtomicBool::new(false));
            let provider = OutpostImageProvider::new(png.clone(), tiff.clone(), was_read.clone());
            let item = unsafe { NSPasteboardItem::new() };

            let png_type = NSString::from_str("public.png");
            let tiff_type = NSString::from_str("public.tiff");
            let types = NSArray::from_retained_slice(&[png_type.clone(), tiff_type.clone()]);
            let provider_proto = objc2::runtime::ProtocolObject::from_ref(&*provider);
            let set_ok = item.setDataProvider_forTypes(provider_proto, &types);
            if !set_ok {
                return Err(MachineError::internal("Could not register macOS clipboard provider."));
            }

            let board = NSPasteboard::generalPasteboard();
            board.clearContents();
            let item_obj: Retained<objc2::runtime::ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>> =
                objc2::runtime::ProtocolObject::from_retained(item.clone());
            let objs = NSArray::from_retained_slice(&[item_obj]);
            if !board.writeObjects(&objs) {
                return Err(MachineError::internal("Could not offer the clipboard image."));
            }
            let initial_change = board.changeCount();

            send_key()?;

            let deadline = Instant::now() + Duration::from_secs(8);
            let run_loop = NSRunLoop::currentRunLoop();
            while !was_read.load(Ordering::SeqCst)
                && !closed.load(Ordering::SeqCst)
                && board.changeCount() == initial_change
                && Instant::now() < deadline
            {
                let until = NSDate::dateWithTimeIntervalSinceNow(0.02);
                run_loop.runUntilDate(&until);
            }

            if board.changeCount() == initial_change {
                let png_data = NSData::with_bytes(&png);
                let tiff_data = NSData::with_bytes(&tiff);
                let _ = item.setData_forType(&png_data, &png_type);
                let _ = item.setData_forType(&tiff_data, &tiff_type);
            }
            Ok(was_read.load(Ordering::SeqCst))
        })
        .await
        .map_err(|e| MachineError::internal(e.to_string()))?
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

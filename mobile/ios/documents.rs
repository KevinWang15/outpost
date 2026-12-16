//! One Rust task per picker. The delegate consumes the reply exactly once,
//! including cancellation or teardown before the user makes a choice.
use outpost_mobile::ui::{Document, DocumentTask};
use std::ffi::{CStr, CString, c_char, c_void};

type Sender = async_channel::Sender<Result<Option<String>, String>>;
unsafe extern "C" {
    fn outpost_preview_html(html: *const c_char) -> bool;
    fn outpost_document(
        operation: i32,
        path: *const c_char,
        context: *mut c_void,
        reply: extern "C" fn(*mut c_void, *const c_char, *const c_char),
    );
}

pub fn preview_html(html: &str) -> bool {
    // UIKit copies the document synchronously on the main thread.
    CString::new(html).is_ok_and(|html| unsafe { outpost_preview_html(html.as_ptr()) })
}
extern "C" fn complete(context: *mut c_void, name: *const c_char, error: *const c_char) {
    // The bridge passes nullable UTF8String pointers valid for this call.
    let read = |ptr: *const c_char| {
        (!ptr.is_null()).then(|| {
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        })
    };
    let sender = unsafe { Box::from_raw(context.cast::<Sender>()) };
    let _ = sender.try_send(match read(error) {
        Some(message) => Err(message),
        None => Ok(read(name)),
    });
}
pub fn document(op: Document, path: String, cx: &mut gpui::App) -> DocumentTask {
    let (tx, rx) = async_channel::bounded(1);
    let Ok(path) = CString::new(path) else {
        return gpui::Task::ready(Err("Invalid file path.".into()));
    };
    // Called on the main thread. The native side copies path before returning.
    unsafe {
        outpost_document(
            op as i32,
            path.as_ptr(),
            Box::into_raw(Box::new(tx)).cast(),
            complete,
        )
    };
    cx.background_executor()
        .spawn(async move { rx.recv().await.unwrap_or(Ok(None)) })
}

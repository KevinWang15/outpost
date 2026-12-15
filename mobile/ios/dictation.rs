use objc2_foundation::NSString;
use outpost_mobile::ui::{SpeechCommand, SpeechEvent};
use std::ffi::{CStr, c_char};

unsafe extern "C" {
    fn outpost_dictate(
        id: i64,
        language: &NSString,
        event: extern "C" fn(i64, *const c_char, *const NSString),
    );
    fn outpost_dictate_finish(id: i64);
    fn outpost_dictate_cancel(id: i64);
}

extern "C" fn event(id: i64, kind: *const c_char, text: *const NSString) {
    // The event name is a C literal. Copy the optional transcript during the callback.
    let kind = unsafe { CStr::from_ptr(kind) }.to_str().unwrap_or_default();
    let text = unsafe { text.as_ref() }
        .map(ToString::to_string)
        .unwrap_or_default();
    SpeechEvent::native(id, kind, text);
}

pub fn on_device(id: i64, command: SpeechCommand) {
    // Like the editor, all audio session operations run on the main thread.
    unsafe {
        match command {
            SpeechCommand::Start(language) => {
                outpost_dictate(id, &NSString::from_str(language), event)
            }
            SpeechCommand::Finish => outpost_dictate_finish(id),
            SpeechCommand::Cancel => outpost_dictate_cancel(id),
        }
    }
}

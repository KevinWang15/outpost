use gpui::{Bounds, Pixels};
use objc2_foundation::NSString;
use outpost_mobile::ui::{Composer, Draft};

unsafe extern "C" {
    fn outpost_editor_layout(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        initial: *const NSString,
        placeholder: &NSString,
        changed: extern "C" fn(),
    );
    fn outpost_editor_read(marked: &mut bool, lines: &mut usize) -> *const NSString;
    fn outpost_editor_hide();
    fn outpost_editor_paste();
    fn outpost_editor_insert(text: &NSString);
}

fn layout(bounds: Bounds<Pixels>, initial: Option<&str>, placeholder: &str) {
    let text = initial.map(NSString::from_str);
    let hint = NSString::from_str(placeholder);
    // UIKit copies the strings before this call returns.
    unsafe {
        outpost_editor_layout(
            bounds.left().into(),
            bounds.top().into(),
            bounds.size.width.into(),
            bounds.size.height.into(),
            text.as_deref().map_or(std::ptr::null(), std::ptr::from_ref),
            &hint,
            Composer::changed,
        );
    }
}

fn read() -> Option<Draft> {
    let mut marked = false;
    let mut lines = 0;
    // Copy the autoreleased NSString immediately, within the same main-thread turn.
    let text = unsafe { outpost_editor_read(&mut marked, &mut lines).as_ref()? }.to_string();
    Some(Draft {
        text,
        marked,
        lines,
    })
}

pub fn init() -> Composer {
    Composer {
        layout,
        read,
        hide: || unsafe { outpost_editor_hide() },
        paste: || unsafe { outpost_editor_paste() },
        insert: |text| unsafe { outpost_editor_insert(&NSString::from_str(text)) },
    }
}

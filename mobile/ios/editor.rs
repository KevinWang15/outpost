use objc2_foundation::NSString;
use outpost_mobile::ui::{Layout, NativeEditor, Snapshot};

unsafe extern "C" {
    fn outpost_editor_layout(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        clip_x: f32,
        clip_y: f32,
        clip_width: f32,
        clip_height: f32,
        initial: *const NSString,
        placeholder: &NSString,
        kind: i32,
        focused: bool,
        changed: extern "C" fn(),
    );
    fn outpost_editor_read(
        marked: &mut bool,
        lines: &mut usize,
        focused: &mut bool,
        submitted: &mut bool,
    ) -> *const NSString;
    fn outpost_editor_hide();
    fn outpost_editor_paste();
    fn outpost_editor_insert(text: &NSString);
}

fn layout(frame: Layout) {
    let text = frame.initial.map(NSString::from_str);
    let hint = NSString::from_str(frame.hint);
    let b = frame.bounds;
    let c = frame.clip;
    // UIKit copies all strings before this call returns.
    unsafe {
        outpost_editor_layout(
            b.left().into(),
            b.top().into(),
            b.size.width.into(),
            b.size.height.into(),
            c.left().into(),
            c.top().into(),
            c.size.width.into(),
            c.size.height.into(),
            text.as_deref().map_or(std::ptr::null(), std::ptr::from_ref),
            &hint,
            frame.kind as i32,
            frame.focused,
            NativeEditor::changed,
        );
    }
}

fn read() -> Option<Snapshot> {
    let (mut marked, mut lines, mut focused, mut submitted) = (false, 0, false, false);
    // Copy the autoreleased value in this main-thread turn.
    let text = unsafe {
        outpost_editor_read(&mut marked, &mut lines, &mut focused, &mut submitted).as_ref()?
    }
    .to_string();
    Some(Snapshot {
        text,
        marked,
        lines,
        focused,
        submitted,
    })
}

pub fn init() -> NativeEditor {
    NativeEditor {
        layout,
        read,
        hide: || unsafe { outpost_editor_hide() },
        paste: || unsafe { outpost_editor_paste() },
        insert: |text| unsafe { outpost_editor_insert(&NSString::from_str(text)) },
    }
}

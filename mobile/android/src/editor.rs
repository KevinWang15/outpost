use ::jni::{
    Env, jni_sig, jni_str,
    objects::{JObject, JValue},
};
use gpui_mobile::android::jni;
use outpost_mobile::ui::{Layout, NativeEditor, Snapshot};
use std::ffi::c_void;

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_Editor_changed(_env: *mut c_void, _class: *mut c_void) {
    NativeEditor::changed();
}

fn with_editor<T>(call: impl FnOnce(&mut Env, &JObject) -> ::jni::errors::Result<T>) -> Option<T> {
    jni::with_env(|env| {
        let activity = jni::activity(env)?;
        env.get_field(
            &activity,
            jni_str!("editor"),
            jni_sig!("Ldev/gpui/mobile/Editor;"),
        )
        .and_then(|v| v.l())
        .and_then(|editor| call(env, &editor))
        .map_err(|error| {
            env.exception_clear();
            log::warn!("Android editor: {error}");
            error.to_string()
        })
    })
    .ok()
}

fn layout(frame: Layout) {
    let bounds = frame.bounds;
    let clip = frame.clip;
    with_editor(|env, editor| {
        let text = match frame.initial {
            Some(text) => env.new_string(text)?.into(),
            None => JObject::null(),
        };
        let hint = env.new_string(frame.hint)?;
        env.call_method(
            editor,
            jni_str!("layout"),
            jni_sig!("(FFFFFFFFLjava/lang/String;Ljava/lang/String;IZ)V"),
            &[
                JValue::Float(bounds.left().into()),
                JValue::Float(bounds.top().into()),
                JValue::Float(bounds.size.width.into()),
                JValue::Float(bounds.size.height.into()),
                JValue::Float(clip.left().into()),
                JValue::Float(clip.top().into()),
                JValue::Float(clip.size.width.into()),
                JValue::Float(clip.size.height.into()),
                JValue::Object(&text),
                JValue::Object(&hint),
                JValue::Int(frame.kind as i32),
                JValue::Bool(frame.focused),
            ],
        )?
        .v()
    });
}

fn read() -> Option<Snapshot> {
    with_editor(|env, editor| {
        let snapshot = env
            .call_method(
                editor,
                jni_str!("read"),
                jni_sig!("()Ldev/gpui/mobile/Editor$Snapshot;"),
                &[],
            )?
            .l()?;
        if snapshot.is_null() {
            return Ok(None);
        }
        let text = env
            .get_field(&snapshot, jni_str!("text"), jni_sig!("Ljava/lang/String;"))?
            .l()?;
        Ok(Some(Snapshot {
            text: jni::get_string(env, &text),
            focused: env
                .get_field(&snapshot, jni_str!("focused"), jni_sig!("Z"))?
                .z()?,
            submitted: env
                .get_field(&snapshot, jni_str!("submitted"), jni_sig!("Z"))?
                .z()?,
            marked: env
                .get_field(&snapshot, jni_str!("marked"), jni_sig!("Z"))?
                .z()?,
            lines: env
                .get_field(&snapshot, jni_str!("lines"), jni_sig!("I"))?
                .i()? as usize,
        }))
    })
    .flatten()
}

pub fn init() -> NativeEditor {
    NativeEditor {
        layout,
        read,
        hide: || {
            with_editor(|env, editor| {
                env.call_method(editor, jni_str!("hide"), jni_sig!("()V"), &[])?
                    .v()
            });
        },
        insert: |text| {
            with_editor(|env, editor| {
                let text = env.new_string(text)?;
                env.call_method(
                    editor,
                    jni_str!("insert"),
                    jni_sig!("(Ljava/lang/String;)V"),
                    &[JValue::Object(&text)],
                )?
                .v()
            });
        },
        paste: || {
            with_editor(|env, editor| {
                env.call_method(editor, jni_str!("paste"), jni_sig!("()V"), &[])?
                    .v()
            });
        },
    }
}

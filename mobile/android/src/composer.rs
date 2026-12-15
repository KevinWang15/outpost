use ::jni::{
    Env, jni_sig, jni_str,
    objects::{JObject, JValue},
};
use gpui::{Bounds, Pixels};
use gpui_mobile::android::jni;
use outpost_mobile::ui::{Composer, Draft};
use std::ffi::c_void;

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_Composer_changed(_env: *mut c_void, _class: *mut c_void) {
    Composer::changed();
}

fn with_editor<T>(call: impl FnOnce(&mut Env, &JObject) -> ::jni::errors::Result<T>) -> Option<T> {
    jni::with_env(|env| {
        let activity = jni::activity(env)?;
        env.get_field(
            &activity,
            jni_str!("composer"),
            jni_sig!("Ldev/gpui/mobile/Composer;"),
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

fn layout(bounds: Bounds<Pixels>, initial: Option<&str>, placeholder: &str) {
    with_editor(|env, editor| {
        let text = match initial {
            Some(text) => env.new_string(text)?.into(),
            None => JObject::null(),
        };
        let hint = env.new_string(placeholder)?;
        env.call_method(
            editor,
            jni_str!("layout"),
            jni_sig!("(FFFFLjava/lang/String;Ljava/lang/String;)V"),
            &[
                JValue::Float(bounds.left().into()),
                JValue::Float(bounds.top().into()),
                JValue::Float(bounds.size.width.into()),
                JValue::Float(bounds.size.height.into()),
                JValue::Object(&text),
                JValue::Object(&hint),
            ],
        )?
        .v()
    });
}

fn read() -> Option<Draft> {
    with_editor(|env, editor| {
        let draft = env
            .get_field(
                editor,
                jni_str!("draft"),
                jni_sig!("Ldev/gpui/mobile/Composer$Draft;"),
            )?
            .l()?;
        if draft.is_null() {
            return Ok(None);
        }
        let text = env
            .get_field(&draft, jni_str!("text"), jni_sig!("Ljava/lang/String;"))?
            .l()?;
        Ok(Some(Draft {
            text: jni::get_string(env, &text),
            marked: env
                .get_field(&draft, jni_str!("marked"), jni_sig!("Z"))?
                .z()?,
            lines: env
                .get_field(&draft, jni_str!("lines"), jni_sig!("I"))?
                .i()? as usize,
        }))
    })
    .flatten()
}

pub fn init() -> Composer {
    Composer {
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

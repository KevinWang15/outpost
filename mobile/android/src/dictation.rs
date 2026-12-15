use ::jni::{
    jni_sig, jni_str,
    objects::{JObject, JValue},
};
use gpui_mobile::android::jni;
use outpost_mobile::ui::{SpeechCommand, SpeechEvent};
use std::ffi::c_void;

pub fn on_device(id: i64, command: SpeechCommand) {
    let (action, language) = match command {
        SpeechCommand::Start(tag) => ("start", tag),
        SpeechCommand::Finish => ("finish", ""),
        SpeechCommand::Cancel => ("cancel", ""),
    };
    let result = jni::with_env(|env| {
        let activity = jni::activity(env)?;
        let action = env.new_string(action).map_err(|e| e.to_string())?;
        let language = env.new_string(language).map_err(|e| e.to_string())?;
        env.call_method(
            &activity,
            jni_str!("dictate"),
            jni_sig!("(JLjava/lang/String;Ljava/lang/String;)V"),
            &[
                JValue::Long(id),
                JValue::Object(&action),
                JValue::Object(&language),
            ],
        )
        .map_err(|e| {
            env.exception_clear();
            e.to_string()
        })?;
        Ok(())
    });
    if result.is_err() {
        SpeechEvent::Failed("Dictation is unavailable. Try again.".into()).publish_native(id);
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_Dictation_event(
    _env: *mut c_void,
    _class: *mut c_void,
    id: i64,
    event: ::jni::sys::jstring,
    text: ::jni::sys::jstring,
) {
    // Copy both Java strings before the callback's local references expire.
    let _ = jni::with_env(|env| {
        let event = unsafe { JObject::from_raw(env, event) };
        let text = unsafe { JObject::from_raw(env, text) };
        SpeechEvent::native(
            id,
            &jni::get_string(env, &event),
            jni::get_string(env, &text),
        );
        Ok(())
    });
}

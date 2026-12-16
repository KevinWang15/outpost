use super::{EVENTS, PlatformEvent};
use outpost_mobile::notifications::Command;

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_Notifications_denied(
    _: *mut std::ffi::c_void,
    _: *mut std::ffi::c_void,
) {
    if let Some(events) = EVENTS.get() {
        let _ = events.try_send(PlatformEvent::NotificationsDenied);
    }
}

pub fn deliver(command: Command) {
    use ::jni::{jni_sig, jni_str, objects::JValue};
    use gpui_mobile::android::jni;
    let (finished, sound) = match command {
        Command::Request => return super::activity_action(jni_str!("requestNotifications")),
        Command::Clear => return super::activity_action(jni_str!("clearNotifications")),
        Command::Show { finished, sound } => (finished, sound),
    };
    let result = jni::with_env(|env| {
        let activity = jni::activity(env)?;
        env.call_method(
            &activity,
            jni_str!("showNotification"),
            jni_sig!("(ZZ)V"),
            &[JValue::Bool(finished), JValue::Bool(sound)],
        )
        .map(|_| ())
        .map_err(|e| {
            env.exception_clear();
            e.to_string()
        })
    });
    if let Err(error) = result {
        log::warn!("Local notification unavailable: {error}");
    }
}

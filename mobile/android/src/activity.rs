//! NativeActivity starts a fresh android_main thread for every Activity. Keep
//! the GPUI dispatcher, window and Phone on one persistent render thread.
//! Only the Activity reference, event pump and native surface are replaceable.
use ::jni::{JavaVM, objects::JObject};
use android_activity::{
    AndroidApp, InputStatus, MainEvent, PollEvent,
    input::{InputEvent, KeyAction},
};
use gpui_mobile::android::{host, jni};
use std::{
    sync::Mutex,
    thread::{self, ThreadId},
};

// A new Activity can receive InitWindow before the old one receives
// TerminateWindow. Serialize the handoff with event delivery so that a late
// teardown can never detach the replacement surface.
static ACTIVE_ACTIVITY: Mutex<Option<ThreadId>> = Mutex::new(None);

fn bind_activity(app: &AndroidApp) -> Result<(), String> {
    // Both pointers belong to the current AndroidApp. Borrow the Activity
    // only for this call. GPUI takes its own global reference.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity = app.activity_as_ptr() as ::jni::sys::jobject;
    vm.attach_current_thread(|env| -> ::jni::errors::Result<_> {
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity)? };
        Ok(jni::set_host_activity(env, &activity))
    })
    .map_err(|err| err.to_string())?
}

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_tag("Outpost")
            .with_max_level(log::LevelFilter::Warn),
    );
    let id = thread::current().id();
    {
        let mut owner = ACTIVE_ACTIVITY.lock().unwrap();
        if let Err(err) = bind_activity(&app) {
            log::error!("Could not bind Android Activity: {err}");
            return;
        }
        if owner.replace(id).is_some() {
            host::surface_destroyed();
        }
        super::start(&app);
    }

    let mut pointers = Vec::new();
    let mut destroyed = false;
    while !destroyed {
        app.poll_events(None, |event| {
            let PollEvent::Main(event) = event else {
                return;
            };
            let mut owner = ACTIVE_ACTIVITY.lock().unwrap();
            if matches!(event, MainEvent::Destroy) {
                destroyed = true;
                if *owner == Some(id) {
                    *owner = None;
                }
                return;
            }
            if *owner != Some(id) {
                return;
            }
            match event {
                MainEvent::InitWindow { .. }
                | MainEvent::WindowResized { .. }
                | MainEvent::ContentRectChanged { .. }
                | MainEvent::InsetsChanged { .. } => {
                    if let Some(window) = app.native_window() {
                        let scale = app.config().density().unwrap_or(160) as f32 / 160.;
                        host::surface_created(window, scale);
                    }
                }
                // Release the native window before returning to Android.
                MainEvent::TerminateWindow { .. } => host::surface_destroyed(),
                MainEvent::Resume { .. } | MainEvent::GainedFocus => host::resumed(),
                MainEvent::Pause | MainEvent::LostFocus => host::paused(),
                MainEvent::InputAvailable => match app.input_events_iter() {
                    Ok(mut events) => while events.next(|event| input(event, &mut pointers)) {},
                    Err(err) => log::error!("Android input: {err}"),
                },
                _ => {}
            }
        });
    }
}

fn input(event: &InputEvent, pointers: &mut Vec<host::Pointer>) -> InputStatus {
    match event {
        InputEvent::MotionEvent(event) => {
            pointers.clear();
            pointers.extend(event.pointers().map(|pointer| host::Pointer {
                id: pointer.pointer_id(),
                x: pointer.x(),
                y: pointer.y(),
            }));
            if !host::motion_event(event.action().into(), event.pointer_index(), pointers) {
                return InputStatus::Unhandled;
            }
        }
        InputEvent::KeyEvent(event) => {
            let action = match event.action() {
                KeyAction::Down => 0,
                KeyAction::Up => 1,
                _ => return InputStatus::Unhandled,
            };
            host::key(
                u32::from(event.key_code()) as i32,
                action,
                event.meta_state().0 as i32,
            );
        }
        _ => return InputStatus::Unhandled,
    }
    InputStatus::Handled
}

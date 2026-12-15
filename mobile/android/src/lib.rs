//! Android lifecycle and platform services. All views and sessions live in outpost-mobile.
#![cfg(target_os = "android")]

mod composer;
mod dictation;

use gpui::{Application, WindowOptions, icons::LucideAssetSource, prelude::*};
use gpui_mobile::{
    StatusBarContentStyle, SystemChromeStyle,
    android::jni,
    packages::{deeplink, url_launcher},
};
use outpost_mobile::ui::{self, Phone, PlatformEvent, PlatformHooks};
use std::{ffi::c_void, sync::OnceLock};

static STORAGE: OnceLock<std::path::PathBuf> = OnceLock::new();
static EVENTS: OnceLock<async_channel::Sender<PlatformEvent>> = OnceLock::new();

// On Android 15+ the app draws edge to edge. A virtual keyboard covers part
// of the surface without sending a resize event to the NativeActivity.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_GpuiActivity_nativeKeyboardInset(
    _env: *mut c_void,
    _class: *mut c_void,
    bottom: f32,
    visible: ::jni::sys::jboolean,
) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.try_send(PlatformEvent::KeyboardInset { bottom, visible });
    }
}

#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_tag("Outpost")
            .with_max_level(log::LevelFilter::Warn),
    );
    jni::install_panic_hook();
    outpost_client::api::install_tls();
    if let Some(path) = app.internal_data_path() {
        let _ = STORAGE.set(path);
    }
    jni::init_platform(&app);
    let platform = jni::shared_platform().expect("initialize Android platform");
    let (tx, rx) = async_channel::bounded(32);
    let _ = EVENTS.set(tx.clone());
    deeplink::set_deep_link_handler(move |url| {
        if url.starts_with("outpost://login/") && url.len() < 128 {
            let _ = tx.try_send(PlatformEvent::OpenUrl(url.to_owned()));
        }
    });
    Application::with_platform(platform.into_rc())
        .with_assets(LucideAssetSource::new())
        .run(move |cx| {
            // Recent Android builds ship only variable Roboto. GPUI's Android
            // renderer matches static faces for regular, semibold and bold.
            let fonts = [
                "SourceSansPro-Regular.ttf",
                "SourceSansPro-SemiBold.ttf",
                "SourceSansPro-Bold.ttf",
                "NotoSansSymbols-Regular-Subsetted.ttf",
                "NotoSansSymbols-Regular-Subsetted2.ttf",
            ]
            .into_iter()
            .filter_map(|name| std::fs::read(format!("/system/fonts/{name}")).ok())
            .map(std::borrow::Cow::Owned)
            .collect();
            if let Err(err) = cx.text_system().add_fonts(fonts) {
                log::warn!("Could not load additional system fonts: {err}");
            }
            ui::init(cx);
            gpui_mobile::set_system_chrome_with_navigation_bar_style(
                &SystemChromeStyle {
                    status_bar_color: Some(0x0c0c0c),
                    status_bar_style: StatusBarContentStyle::Light,
                    navigation_bar_color: Some(0x0c0c0c),
                },
                StatusBarContentStyle::Light,
            );
            let platform = PlatformHooks {
                login_store: Some(store),
                open: |url, _| url_launcher::launch_url(url).unwrap_or(false),
                dismiss: || {},
                settings,
                chime: || activity_action(::jni::jni_str!("playChime")),
                show_keyboard: |_| activity_action(::jni::jni_str!("showKeyboard")),
                storage: || STORAGE.get().cloned(),
                document: Some(document),
            };
            cx.open_window(WindowOptions::default(), |w, cx| {
                w.set_haptic_handler(|feedback| {
                    use gpui::HapticFeedback;
                    activity_action(match feedback {
                        HapticFeedback::Selection => ::jni::jni_str!("selectionFeedback"),
                        HapticFeedback::Impact => ::jni::jni_str!("impactFeedback"),
                        HapticFeedback::LongPress => ::jni::jni_str!("holdFeedback"),
                    });
                });
                cx.new(|cx| {
                    Phone::start(rx, platform, w, cx)
                        .with_composer(composer::init(), cx)
                        .with_native_dictation(dictation::on_device, w, cx)
                })
            })
            .expect("open Android terminal");
            cx.activate(true);
        });
}

fn settings(update: Option<u16>) -> u16 {
    use ::jni::{jni_sig, jni_str, objects::JValue};
    jni::with_env(|env| {
        let activity = jni::activity(env)?;
        let bits = update.map(i32::from).unwrap_or(-1);
        env.call_method(
            &activity,
            jni_str!("foregroundAlerts"),
            jni_sig!("(I)I"),
            &[JValue::Int(bits)],
        )
        .and_then(|v| v.i())
        .map(|v| v as u16)
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .unwrap_or_default()
}

fn activity_action(method: &::jni::strings::JNIStr) {
    use ::jni::jni_sig;
    let _ = jni::with_env(|env| {
        let activity = jni::activity(env)?;
        env.call_method(&activity, method, jni_sig!("()V"), &[])
            .map(|_| ())
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })
    });
}

fn document(op: ui::Document, path: String, cx: &mut gpui::App) -> ui::DocumentTask {
    use ::jni::{jni_sig, jni_str, objects::JValue};
    cx.background_executor().spawn(async move {
        jni::with_env(|env| {
            let activity = jni::activity(env)?;
            let name = env.new_string(path).map_err(|e| e.to_string())?;
            let item = env
                .call_method(
                    &activity,
                    jni_str!("document"),
                    jni_sig!("(ILjava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Int(op as i32), JValue::Object(&name)],
                )
                .and_then(|v| v.l())
                .map_err(|_| {
                    env.exception_clear();
                    if op == ui::Document::Clipboard {
                        "Copy a supported image and try again."
                    } else {
                        "Couldn’t access this file. Check storage space and permissions."
                    }
                    .to_owned()
                })?;
            Ok((!item.is_null()).then(|| jni::get_string(env, &item)))
        })
    })
}

fn store(
    op: outpost_mobile::ui::LoginOperation,
    cx: &mut gpui::App,
) -> outpost_mobile::ui::LoginTask {
    use ::jni::{jni_sig, jni_str, objects::JValue};
    use outpost_mobile::ui::LoginOperation;
    cx.background_executor().spawn(async move {
        let (operation, data) = match op {
            LoginOperation::Read => ("read", String::new()),
            LoginOperation::Write(data) => ("write", data),
            LoginOperation::Clear => ("clear", String::new()),
        };
        jni::with_env(|env| {
            let activity = jni::activity(env)?;
            let op = env.new_string(operation).map_err(|e| e.to_string())?;
            let data = env.new_string(data).map_err(|e| e.to_string())?;
            let item = env
                .call_method(
                    &activity,
                    jni_str!("savedLogin"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(&op), JValue::Object(&data)],
                )
                .and_then(|v| v.l())
                .map_err(|e| {
                    env.exception_clear();
                    e.to_string()
                })?;
            Ok((!item.is_null()).then(|| jni::get_string(env, &item)))
        })
        .map_err(|_| ())
    })
}

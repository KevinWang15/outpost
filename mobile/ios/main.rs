#[cfg(any(target_os = "ios", target_os = "macos"))]
mod alerts;
#[cfg(target_os = "ios")]
mod dictation;
#[cfg(target_os = "ios")]
mod documents;
#[cfg(target_os = "ios")]
mod editor;
#[cfg(target_os = "ios")]
mod notifications;

#[cfg(any(target_os = "ios", target_os = "macos"))]
fn main() {
    use gpui::{prelude::*, *};
    use outpost_mobile::{
        replay::Example,
        ui::{Phone, PlatformEvent, PlatformHooks},
    };
    outpost_client::api::install_tls();
    // Allow deterministic preview launches without a live account.
    let preview =
        std::env::args().any(|arg| matches!(arg.as_str(), "--preview" | "--wide" | "--compose"));
    let example = if std::env::args().any(|arg| arg == "--wide") {
        Example::Desktop
    } else {
        Example::Compact
    };
    let compose = std::env::args().any(|arg| arg == "--compose");
    let app = gpui_platform::application().with_assets(icons::LucideAssetSource::new());
    let (links, callbacks) = async_channel::bounded(8);
    #[cfg(target_os = "ios")]
    let _ = notifications::EVENTS.set(links.clone());
    app.on_open_urls(move |urls| {
        for url in urls {
            if url.starts_with("outpost://login/") && url.len() < 128 {
                let _ = links.try_send(PlatformEvent::OpenUrl(url));
            }
        }
    });
    app.run(move |cx| {
        outpost_mobile::ui::init(cx);
        #[cfg(target_os = "ios")]
        gpui_ios::ios::set_status_bar_style(gpui_ios::StatusBarContentStyle::Light);
        #[cfg(target_os = "ios")]
        let options = WindowOptions::default();
        #[cfg(target_os = "macos")]
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Outpost · iOS preview".into()),
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(390.), px(750.)),
                cx,
            ))),
            window_min_size: Some(size(px(320.), px(300.))),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            cx.new(|cx| {
                if compose {
                    cx.on_next_frame(window, |phone: &mut Phone, w, cx| phone.compose(w, cx));
                }
                let phone = if preview {
                    Phone::new(example, window, cx)
                } else {
                    Phone::start(
                        callbacks,
                        PlatformHooks {
                            #[cfg(target_os = "ios")]
                            notifications: Some(notifications::deliver),
                            #[cfg(target_os = "macos")]
                            notifications: None,
                            #[cfg(target_os = "ios")]
                            login_store: Some(keychain),
                            #[cfg(target_os = "macos")]
                            login_store: None,
                            open: |url, cx| {
                                cx.open_url(url);
                                true
                            },
                            #[cfg(target_os = "ios")]
                            preview_html: Some(documents::preview_html),
                            #[cfg(target_os = "macos")]
                            preview_html: None,
                            dismiss: dismiss_browser,
                            settings: alerts::settings,
                            chime: alerts::chime,
                            show_keyboard: Window::request_virtual_keyboard,
                            storage: || Some(std::env::temp_dir()),
                            #[cfg(target_os = "ios")]
                            document: Some(documents::document),
                            #[cfg(target_os = "macos")]
                            document: None,
                        },
                        window,
                        cx,
                    )
                };
                #[cfg(target_os = "ios")]
                let phone = phone
                    .with_editor(editor::init(), window, cx)
                    .with_native_dictation(dictation::on_device, window, cx);
                phone
            })
        })
        .expect("open mobile terminal");
        #[cfg(target_os = "macos")]
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

#[cfg(not(any(target_os = "ios", target_os = "macos")))]
fn main() {
    eprintln!("Build outpost-ios for iOS or run the macOS preview.");
    std::process::exit(1);
}

// GPUI presents an in-app Safari controller. A deep link delivers the code
// without closing that controller, so dismiss it only for a matched callback.
#[cfg(target_os = "ios")]
fn dismiss_browser() {
    use objc2::{
        MainThreadMarker,
        runtime::{AnyClass, NSObjectProtocol},
    };
    use objc2_ui_kit::{UIApplication, UIWindowScene};
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(safari) = AnyClass::get(c"SFSafariViewController") else {
        return;
    };
    for scene in UIApplication::sharedApplication(mtm)
        .connectedScenes()
        .iter()
    {
        if let Some(scene) = scene.downcast_ref::<UIWindowScene>()
            && let Some(root) = scene.keyWindow().and_then(|w| w.rootViewController())
            && let Some(sheet) = root.presentedViewController()
            && sheet.isKindOfClass(safari)
        {
            sheet.dismissViewControllerAnimated_completion(true, None);
        }
    }
}

#[cfg(target_os = "macos")]
fn dismiss_browser() {}

#[cfg(target_os = "ios")]
fn keychain(
    op: outpost_mobile::ui::LoginOperation,
    cx: &mut gpui::App,
) -> outpost_mobile::ui::LoginTask {
    use outpost_mobile::ui::LoginOperation;
    const SERVICE: &str = "dev.outpost.ios.login.v1";
    let job = match op {
        LoginOperation::Read => {
            let read = cx.read_credentials(SERVICE);
            return cx.spawn(async move |_| {
                let item = read.await.map_err(|_| ())?;
                item.map(|(_, bytes)| String::from_utf8(bytes).map_err(|_| ()))
                    .transpose()
            });
        }
        LoginOperation::Write(value) => cx.write_credentials(SERVICE, "default", value.as_bytes()),
        LoginOperation::Clear => cx.delete_credentials(SERVICE),
    };
    cx.spawn(async move |_| job.await.map(|_| None).map_err(|_| ()))
}

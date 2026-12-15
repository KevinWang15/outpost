//! Local development target. The native app and browser share the Phone root.
#[cfg(target_family = "wasm")]
mod device;

#[cfg(not(target_family = "wasm"))]
fn main() {
    eprintln!("Run npm run dev:mobile to open the browser preview.");
    std::process::exit(1);
}

#[cfg(target_family = "wasm")]
fn main() {
    use gpui::{WindowOptions, icons::LucideAssetSource, prelude::*};
    use outpost_mobile::ui::{self, Phone};

    gpui_web::init_logging();
    log::set_max_level(log::LevelFilter::Warn);
    let window = web_sys::window().expect("browser window");
    let keyboard = window
        .document()
        .and_then(|d| d.get_element_by_id("virtual-keyboard"));
    let query = window.location().search().unwrap_or_default();
    let scene = web_sys::UrlSearchParams::new_with_str(&query)
        .ok()
        .and_then(|params| params.get("screen"))
        .unwrap_or_default();
    let platform = gpui_web::WebPlatform::new_with_backend_and_font_fallback(
        false,
        gpui_web::WebBackendPreference::Auto,
        gpui_web::CanvasFontFallback::EmojiAndCjk,
    )
    .with_touch_emulation(keyboard);
    gpui::Application::with_platform(std::rc::Rc::new(platform))
        .with_assets(LucideAssetSource::new())
        .run(move |cx| {
            cx.text_system()
                .add_bundled_fonts()
                .expect("load preview fonts");
            ui::init(cx);
            cx.open_window(WindowOptions::default(), |w, cx| {
                cx.new(|cx| {
                    if scene == "live" {
                        let server = device::server();
                        outpost_client::browser::configure(&server).expect("valid preview server");
                        let (tx, rx) = async_channel::unbounded();
                        Phone::browser_live(&server, rx, device::hooks(tx), w, cx)
                    } else {
                        Phone::browser_preview(&scene, w, cx)
                    }
                })
            })
            .expect("open phone preview");
            cx.activate(true);
        });
}

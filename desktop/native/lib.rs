use outpost_native_ui::agent_mark;
mod alerts;
mod bridge;
mod service;
mod clipboard_image;
pub(crate) use outpost_vt::colors;
mod hub;
mod instance;
mod layout;
mod menu;
mod prefs;
mod pty;
mod sound;
mod ssh_bridge;
mod terminal;
mod workspace;

use gpui::{
    components::{Theme, init_components},
    icons::LucideAssetSource,
    prelude::*,
    *,
};
use workspace::Workspace;

pub type LocalServerLauncher =
    Box<dyn FnOnce(Box<dyn Fn() + Send>) -> Result<(), String> + Send>;

pub fn run() {
    run_desktop(None);
}

#[cfg(feature = "all-in-one")]
pub fn run_all_in_one(launch_local_server: LocalServerLauncher) {
    run_desktop(Some(launch_local_server));
}

fn run_desktop(launch_local_server: Option<LocalServerLauncher>) {
    let app = gpui_platform::application().with_assets(LucideAssetSource::new());
    let (links, queue) = async_channel::unbounded();
    let urls = std::env::args()
        .skip(1)
        .filter(|s| s.starts_with("outpost://"))
        .collect();
    let Some(_owner) =
        instance::claim(&bridge::data_dir(), urls, links.clone()).expect("Open desktop profile")
    else {
        return;
    };
    app.on_open_urls(move |urls| {
        for url in urls {
            let _ = links.try_send(url);
        }
    });
    app.run(move |cx| {
        init(cx);
        menu::init(cx);
        workspace::record_open_tabs(cx);
        let local = queue.is_empty();
        hub::Hub::start(queue, launch_local_server.is_some(), cx);
        let window = open_workspace(local, cx).expect("Open Outpost window");
        if let Some(launch) = launch_local_server {
            let bridge = cx.global::<hub::Hub>().bridge.clone();
            let err_bridge = bridge.clone();
            let (done_tx, done_rx) = async_channel::bounded::<Result<(), String>>(1);
            let worker_tx = done_tx.clone();
            let spawn_result = std::thread::Builder::new()
                .name("outpost-local-server".into())
                .spawn(move || {
                    let starting_bridge = bridge.clone();
                    let on_starting: Box<dyn Fn() + Send> = Box::new(move || {
                        if let Some(b) = &starting_bridge {
                            b.call(serde_json::json!({
                                "op": "localServerState",
                                "starting": true,
                            }));
                        }
                    });
                    let result = launch(on_starting);
                    if let Some(b) = &bridge {
                        b.call(serde_json::json!({
                            "op": "localServerState",
                            "starting": false,
                        }));
                    }
                    let _ = worker_tx.send_blocking(result);
                });
            if let Err(err) = spawn_result {
                if let Some(b) = &err_bridge {
                    b.call(serde_json::json!({
                        "op": "localServerState",
                        "starting": false,
                    }));
                }
                let _ = done_tx.send_blocking(Err(format!("Could not start local server thread: {err}")));
            }
            cx.spawn(async move |cx| {
                if let Ok(Err(message)) = done_rx.recv().await {
                    cx.update(|cx| {
                        let target = cx
                            .active_window()
                            .and_then(|h| h.downcast::<Workspace>())
                            .or_else(|| {
                                cx.windows()
                                    .into_iter()
                                    .find_map(|h| h.downcast::<Workspace>())
                            })
                            .or(Some(window));
                        if let Some(w) = target {
                            let _ = w.update(cx, |_, w, cx| {
                                w.prompt(
                                    PromptLevel::Critical,
                                    "Could not start the local server",
                                    Some(&message),
                                    &["OK"],
                                    cx,
                                )
                            });
                        }
                    });
                }
            })
            .detach();
        }
        cx.on_window_closed(|cx, _| {
            let has_workspace = cx
                .windows()
                .into_iter()
                .any(|h| h.downcast::<Workspace>().is_some());
            if !has_workspace {
                alerts::AlertManager::dismiss_all(cx);
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

fn open_workspace(local: bool, cx: &mut App) -> anyhow::Result<WindowHandle<Workspace>> {
    open_workspace_at(local, None, cx)
}

fn open_workspace_at(
    local: bool,
    placement: Option<(Bounds<Pixels>, Option<DisplayId>)>,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<Workspace>> {
    let (bounds, display_id) =
        placement.unwrap_or_else(|| (Bounds::centered(None, size(px(1100.), px(740.)), cx), None));
    let opts = WindowOptions {
        app_owns_titlebar_drag: true,
        display_id,
        app_id: Some("dev.outpost.desktop".into()),
        titlebar: Some(TitlebarOptions {
            title: Some("Outpost".into()),
            appears_transparent: cfg!(any(target_os = "macos", windows)),
            traffic_light_position: cfg!(target_os = "macos").then(|| point(px(14.), px(13.))),
        }),
        window_background: WindowBackgroundAppearance::Blurred,
        backdrop_blur_radius: Some(px(22.)),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(480.), px(320.))),
        inactive_frame_interval: Some(std::time::Duration::from_micros(16_667)),
        ..Default::default()
    };
    cx.open_window(opts, |w, cx| cx.new(|cx| Workspace::new(local, w, cx)))
}

fn init(cx: &mut App) {
    init_components(cx);
    alerts::AlertManager::init(cx);
    let theme = outpost_native_ui::dark_theme(crate::terminal::FAMILY);
    Theme::set_global(theme, cx);
}
#[cfg(feature = "ui-tests")]
pub use workspace::{capture_onboarding_screenshots, exercise_workspace};

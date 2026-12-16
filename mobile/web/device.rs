//! Device services supplied by this preview tab. Credentials are only kept
//! across reloads when the user opts in and never shared across servers.
use async_channel::Sender;
use gpui::{App, Task, Window};
use outpost_mobile::ui::{Document, DocumentTask, LoginOperation, PlatformEvent, PlatformHooks};
use std::sync::OnceLock;
use wasm_bindgen::{JsCast, prelude::*};

#[wasm_bindgen(js_namespace = outpostPhone)]
extern "C" {
    pub fn server() -> String;
    fn open(url: &str) -> bool;
    fn preview(html: &str) -> bool;
    fn dismiss();
    fn chime();
    #[wasm_bindgen(catch)]
    async fn permission() -> Result<bool, JsValue>;
    fn notify(finished: bool, sound: bool);
    fn clearNotifications();
    #[wasm_bindgen(catch)]
    async fn choose(clipboard: bool) -> Result<JsValue, JsValue>;
}

static EVENTS: OnceLock<Sender<PlatformEvent>> = OnceLock::new();

#[wasm_bindgen]
pub fn callback(url: String) {
    if let Some(events) = EVENTS.get() {
        let _ = events.try_send(PlatformEvent::OpenUrl(url));
    }
}

fn store(op: LoginOperation) -> Result<Option<String>, JsValue> {
    let storage = web_sys::window()
        .unwrap()
        .session_storage()?
        .ok_or(JsValue::NULL)?;
    let key = format!("outpost.preview.login.{}", server());
    match op {
        LoginOperation::Read => return storage.get_item(&key),
        LoginOperation::Write(value) => storage.set_item(&key, &value)?,
        LoginOperation::Clear => storage.remove_item(&key)?,
    }
    Ok(None)
}

fn settings(bits: Option<u16>) -> u16 {
    let Some(storage) = web_sys::window().unwrap().session_storage().ok().flatten() else {
        return 0;
    };
    let key = "outpost.preview.settings";
    if let Some(value) = bits {
        let _ = storage.set_item(key, &value.to_string());
    }
    storage
        .get_item(key)
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or_default()
}

fn document(op: Document, _: String, cx: &mut App) -> DocumentTask {
    cx.spawn(async move |_| {
        let value = choose(op == Document::Clipboard).await.map_err(|err| {
            err.dyn_ref::<web_sys::js_sys::Error>()
                .map(|e| String::from(e.message()))
                .unwrap_or_else(|| "Could not open the file or clipboard.".into())
        })?;
        if value.is_null() {
            return Ok(None);
        }
        let file = value
            .dyn_into::<web_sys::File>()
            .map_err(|_| "Choose a file.")?;
        Ok(Some(outpost_client::browser::files::select(file)))
    })
}

pub fn hooks(events: Sender<PlatformEvent>) -> PlatformHooks {
    assert!(EVENTS.set(events).is_ok());
    PlatformHooks {
        notifications: Some(|command| {
            use outpost_mobile::notifications::Command;
            match command {
                Command::Request => wasm_bindgen_futures::spawn_local(async {
                    if !permission().await.unwrap_or(false)
                        && let Some(events) = EVENTS.get()
                    {
                        let _ = events.try_send(PlatformEvent::NotificationsDenied);
                    }
                }),
                Command::Show { finished, sound } => notify(finished, sound),
                Command::Clear => clearNotifications(),
            }
        }),
        login_store: Some(|op, _| Task::ready(store(op).map_err(|_| ()))),
        open: |url, _| open(url),
        preview_html: Some(|html| preview(html)),
        dismiss: || dismiss(),
        settings,
        chime: || chime(),
        show_keyboard: Window::request_virtual_keyboard,
        storage: || None,
        document: Some(document),
    }
}

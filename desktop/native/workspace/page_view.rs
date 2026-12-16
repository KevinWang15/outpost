//! HTML and PDF previews in the system's web view (wry: WebView2 on Windows,
//! WKWebView on macOS), a native view placed over the file viewer's stage.
//!
//! An HTML file runs in a sandboxed frame inside a small page of Outpost's own,
//! so its scripts have an opaque origin and cannot navigate the viewer. Its links
//! carry `target="_blank"`, and every new window it asks for opens in the system
//! browser instead. A PDF shows in the web view's own viewer, and a link in it
//! opens in the browser too. The web view keeps no data between previews, takes
//! no downloads and grants no permissions.

use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId,
    Pixels, Style, Window, relative,
};
use std::{cell::RefCell, panic::Location, rc::Rc, sync::Arc};

/// What a page preview shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageKind {
    #[cfg(web_view)]
    Html,
    Pdf,
}

/// One file's page preview. Dropping it removes the web view from the window.
pub(crate) struct PageView {
    state: Rc<RefCell<State>>,
}

struct State {
    #[cfg(web_view)]
    bounds: Option<Bounds<Pixels>>,
    view: View,
}

enum View {
    /// The first layout hands the source to the foreground task.
    #[cfg(web_view)]
    Pending(Option<web::Source>),
    #[cfg(web_view)]
    Shown(wry::WebView),
    Failed(String),
}

impl PageView {
    /// A preview of `bytes`; the links it opens arrive on `open`.
    pub fn new(kind: PageKind, bytes: Arc<Vec<u8>>, open: async_channel::Sender<String>) -> Self {
        #[cfg(web_view)]
        let state = State {
            bounds: None,
            view: View::Pending(Some(web::Source { kind, bytes, open })),
        };
        #[cfg(not(web_view))]
        let state = {
            let _ = (kind, bytes, open);
            State {
                view: View::Failed("PDF previews need Outpost Desktop on macOS or Windows.".into()),
            }
        };
        Self {
            state: Rc::new(RefCell::new(state)),
        }
    }

    /// Why the web view could not be shown, when it could not.
    pub fn failure(&self) -> Option<String> {
        match &self.state.borrow().view {
            View::Failed(reason) => Some(reason.clone()),
            #[cfg(web_view)]
            _ => None,
        }
    }

    /// The element that holds the web view's place in the stage.
    pub fn element(&self) -> PageElement {
        PageElement {
            state: self.state.clone(),
        }
    }
}

/// Fills its parent and keeps the web view over it, creating the view after the
/// first frame lays it out.
pub(crate) struct PageElement {
    #[cfg_attr(not(web_view), allow(dead_code))]
    state: Rc<RefCell<State>>,
}

impl Element for PageElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, None, cx), ())
    }

    #[cfg_attr(not(web_view), allow(unused_variables))]
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        #[cfg(web_view)]
        web::place(&self.state, bounds, window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// An HTML file that opens its links and form results in a new window
/// (`framedPage` in backend/fileViews.ts).
#[cfg(any(web_view, test))]
fn framed(html: &[u8]) -> Vec<u8> {
    let head = &html[..html.len().min(1024)];
    let start = head.strip_prefix(b"\xef\xbb\xbf").map_or(0, |_| 3);
    let rest = &head[start..];
    let skipped = rest.len() - rest.trim_ascii_start().len();
    let at = rest[skipped..]
        .get(..9)
        .filter(|tag| tag.eq_ignore_ascii_case(b"<!doctype"))
        .and_then(|_| rest[skipped..].iter().position(|&b| b == b'>'))
        .map_or(0, |end| start + skipped + end + 1);
    [&html[..at], b"<base target=\"_blank\">", &html[at..]].concat()
}

/// Whether the system browser should open a link a page asked for.
#[cfg(any(web_view, test))]
fn browsable(url: &str) -> bool {
    let url = url.as_bytes();
    [&b"https://"[..], b"http://", b"mailto:"]
        .iter()
        .any(|scheme| url.len() > scheme.len() && url[..scheme.len()].eq_ignore_ascii_case(scheme))
}

#[cfg(web_view)]
mod web {
    use super::*;

    /// Where the web view finds the file. wry serves a custom protocol as
    /// `http://<scheme>.localhost` on Windows and as `<scheme>://localhost` on macOS.
    #[cfg(target_os = "windows")]
    const ORIGIN: &str = "http://outpost-preview.localhost";
    #[cfg(target_os = "macos")]
    const ORIGIN: &str = "outpost-preview://localhost";

    /// The sandbox the file's frame runs in: no `allow-same-origin` and no
    /// `allow-top-navigation`.
    const SANDBOX: &str = "allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox";

    /// What the web view shows, until it is built.
    pub(super) struct Source {
        pub kind: PageKind,
        pub bytes: Arc<Vec<u8>>,
        /// Links the page opens, for the workspace to hand to the system browser.
        pub open: async_channel::Sender<String>,
    }

    /// Keep the web view over `bounds`, asking for it once it has a place.
    pub(super) fn place(state: &Rc<RefCell<State>>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let mut current = state.borrow_mut();
        let moved = current.bounds.replace(bounds) != Some(bounds);
        let source = match &mut current.view {
            View::Pending(source) => source.take(),
            View::Shown(view) if moved => {
                let _ = view.set_bounds(rect(bounds));
                None
            }
            _ => None,
        };
        let Some(source) = source else { return };
        let state = Rc::downgrade(state);
        window.spawn(cx, async move |cx| {
            // A preview closed before its first frame never builds a web view.
            let Some(state) = state.upgrade() else { return };
            let Some(bounds) = state.borrow().bounds else { return };

            #[cfg(target_os = "windows")]
            let result = {
                use wry::raw_window_handle::{HasWindowHandle, WindowHandle};

                // WebView2 pumps Windows messages during construction. Even window.defer
                // holds the App mutably and a nested GPUI task can abort the process.
                // Borrow GPUI only long enough to get the parent HWND.
                let Ok(parent) = cx.update(|window, _| {
                    HasWindowHandle::window_handle(window).map(|handle| handle.as_raw())
                }) else { return };
                parent.map_err(wry::Error::from).and_then(|raw| {
                    // SAFETY: The HWND comes from this live window on its UI thread.
                    // No yield before wry reads it to create the native child.
                    let parent = unsafe { WindowHandle::borrow_raw(raw) };
                    build(source, bounds, &parent)
                })
            };
            #[cfg(target_os = "macos")]
            let Ok(result) = cx.update(|window, _| build(source, bounds, window)) else { return };

            let view = match result {
                Ok(view) => View::Shown(view),
                Err(error) => View::Failed(format!("The page could not be shown: {error}")),
            };
            // The window may have resized while WebView2 was starting.
            if let (View::Shown(view), Some(latest)) = (&view, state.borrow().bounds)
                && latest != bounds
            {
                let _ = view.set_bounds(rect(latest));
            }
            state.borrow_mut().view = view;
            let _ = cx.update(|window, _| window.refresh());
        }).detach();
    }

    fn rect(bounds: Bounds<Pixels>) -> wry::Rect {
        use wry::dpi::{LogicalPosition, LogicalSize};
        wry::Rect {
            position: LogicalPosition::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)).into(),
            size: LogicalSize::new(f32::from(bounds.size.width), f32::from(bounds.size.height)).into(),
        }
    }

    /// The page around an HTML file's frame.
    fn frame_page() -> String {
        format!(
            "<!doctype html><meta charset=\"utf-8\"><style>html,body{{margin:0;height:100%;background:#fff}}\
             iframe{{display:block;border:0;width:100%;height:100%}}</style>\
             <iframe src=\"/file\" sandbox=\"{SANDBOX}\"></iframe>"
        )
    }

    fn build(
        source: Source,
        bounds: Bounds<Pixels>,
        window: &impl wry::raw_window_handle::HasWindowHandle,
    ) -> Result<wry::WebView, wry::Error> {
        use std::{borrow::Cow, cell::Cell, time::Instant};
        use wry::{
            NewWindowResponse, PermissionResponse, WebContext, WebViewBuilder,
            http::{Response, header::CONTENT_TYPE},
        };

        let Source { kind, bytes, open } = source;
        // A page cannot flood the browser: it opens at most one link a second.
        let opener = {
            let last = Cell::new(None::<Instant>);
            Rc::new(move |url: String| {
                let now = Instant::now();
                if browsable(&url) && last.get().is_none_or(|at| now.duration_since(at).as_secs_f32() >= 1.) {
                    last.set(Some(now));
                    let _ = open.try_send(url);
                }
            })
        };
        let protocol = move |_: wry::WebViewId<'_>, request: wry::http::Request<Vec<u8>>| {
            let (status, mime, body): (u16, &str, Cow<'static, [u8]>) = match (kind, request.uri().path()) {
                (PageKind::Pdf, "/") => (200, "application/pdf", Cow::Owned(bytes.to_vec())),
                (PageKind::Html, "/") => (200, "text/html; charset=utf-8", Cow::Owned(frame_page().into_bytes())),
                (PageKind::Html, "/file") => (200, "text/html; charset=utf-8", Cow::Owned(framed(&bytes))),
                _ => (404, "text/plain", Cow::Borrowed(&b"Not found"[..])),
            };
            Response::builder()
                .status(status)
                .header(CONTENT_TYPE, mime)
                .header("Cache-Control", "no-store")
                .header("X-Content-Type-Options", "nosniff")
                .body(body)
                .expect("a static response")
        };
        let mut context = WebContext::new(Some(crate::bridge::data_dir().join("WebView")));
        let mut builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_bounds(rect(bounds))
            .with_custom_protocol("outpost-preview".into(), protocol)
            .with_url(format!("{ORIGIN}/"))
            .with_incognito(true)
            .with_focused(false)
            .with_background_color((255, 255, 255, 255))
            .with_download_started_handler(|_, _| false)
            .with_permission_handler(|_| PermissionResponse::Deny)
            .with_new_window_req_handler({
                let opener = opener.clone();
                move |url, _| {
                    opener(url);
                    NewWindowResponse::Deny
                }
            });
        // An HTML file's frame is sandboxed, so only a PDF's own links can navigate the view.
        if kind == PageKind::Pdf {
            builder = builder.with_navigation_handler(move |url| {
                if url.starts_with(ORIGIN) {
                    return true;
                }
                opener(url);
                false
            });
        }
        builder.build_as_child(window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_framed_page_opens_links_in_a_new_window_after_its_doctype() {
        let base = "<base target=\"_blank\">";
        let framed = |html: &str| String::from_utf8(framed(html.as_bytes())).unwrap();
        assert_eq!(framed("<!DOCTYPE html><p>x"), format!("<!DOCTYPE html>{base}<p>x"));
        assert_eq!(framed("\u{feff}  <!doctype html>\n<p>"), format!("\u{feff}  <!doctype html>{base}\n<p>"));
        assert_eq!(framed("<html><p>"), format!("{base}<html><p>"));
        assert_eq!(framed(""), base);
    }

    #[test]
    fn only_web_and_mail_links_reach_the_browser() {
        assert!(browsable("https://example.com/a"));
        assert!(browsable("HTTP://example.com"));
        assert!(browsable("mailto:someone@example.com"));
        for url in ["file:///etc/passwd", "javascript:alert(1)", "ms-settings:", "https://", "outpost://x"] {
            assert!(!browsable(url), "{url}");
        }
    }
}

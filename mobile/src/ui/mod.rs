//! Phone navigation, terminal chrome and replay controls. The platform only
//! launches this view and forwards browser callbacks.
mod chrome;
mod connection;
mod create;
mod home;
mod input;
mod login;
mod terminal;
mod tools;
use tools::Tool;

use crate::{
    account::{Account, Catalogue, SignIn},
    live::{Live, Screen, Status},
    replay::Example,
    viewport::{Viewport, Zoom},
};
use gpui::{
    components::{ComponentSize, InputState, TextBoxEvent, TextBoxState, Theme, init_components},
    icons::{LucideIcon, lucide_icon},
    prelude::*,
    *,
};
use outpost_client::{auth::SessionChoice, panes::StartPolicy};
use outpost_terminal_view::paint::{FAMILY, Grid, decode};
use std::{collections::HashMap, sync::Arc, time::Duration};

const BLACK: u32 = 0x0c0c0c;
const PANEL: u32 = 0x111111;
const BORDER: u32 = 0x242424;
const TEXT: u32 = 0xe6e6e6;
const MUTED: u32 = 0x9b9b9b;
const WHITE: u32 = 0xffffff;
type Bitmap = (Arc<RenderImage>, f32, f32);

pub fn init(cx: &mut App) {
    init_components(cx);
    let mut theme = outpost_native_ui::dark_theme(FAMILY);
    theme.radius_md = px(13.);
    theme.input_bg = rgb(0x191919).into();
    theme.placeholder = rgb(0x929292).into();
    Theme::set_global(theme, cx);
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Page {
    Welcome,
    Sessions,
    New,
    Preview,
    Terminal,
}

/// Each launcher supplies its system browser and protected account storage.
pub enum LoginOperation {
    Read,
    Write(String),
    Clear,
}
pub type LoginTask = Task<Result<Option<String>, ()>>;

#[derive(Clone, Copy)]
pub struct PlatformHooks {
    pub login_store: Option<fn(LoginOperation, &mut App) -> LoginTask>,
    pub open: fn(&str, &mut App) -> bool,
    pub dismiss: fn(),
}

/// Events arriving on a platform thread. Insets are in logical pixels and
/// describe only occlusion of the Rust surface, never the full display.
pub enum PlatformEvent {
    OpenUrl(String),
    KeyboardInset(f32),
}

pub struct Phone {
    keyboard_inset: Pixels,
    platform: Option<PlatformHooks>,
    remember: bool,
    storing: bool,
    page: Page,
    address: Entity<TextBoxState>,
    filter: Entity<InputState>,
    account: Option<Arc<Account>>,
    signing_in: Option<SignIn>,
    catalogue: Catalogue,
    creation: Option<create::Form>,
    selected: Option<SessionChoice>,
    job: Option<Task<()>>,
    notice: Option<String>,
    live: Option<Live>,
    stream: Option<Task<()>>,
    screen: Screen,
    viewport: Viewport,
    grid: Option<Grid>,
    zoom: Zoom,
    example: Example,
    frame: usize,
    playback: Option<Task<()>>,
    logo: Bitmap,
    images: HashMap<String, terminal::ImageState>,
    focus: FocusHandle,
    draft: Entity<TextBoxState>,
    drafts: HashMap<String, (String, bool)>,
    interrupted_scroll: Option<(Point<Pixels>, std::time::Instant)>,
    tool: Tool,
    inspection: crate::inspection::Inspection,
    query: Entity<InputState>,
    search_update: Option<Task<()>>,
}

impl Phone {
    /// Launch the normal server sign-in flow, listening for OS-delivered URLs.
    pub fn start(
        callbacks: async_channel::Receiver<PlatformEvent>,
        platform: PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn(async move |this, cx| {
            while let Ok(event) = callbacks.recv().await {
                if this
                    .update(cx, |s, cx| match event {
                        PlatformEvent::OpenUrl(link) => {
                            s.login_callback(&link, platform.dismiss, cx)
                        }
                        PlatformEvent::KeyboardInset(bottom) => {
                            s.keyboard_inset = px(bottom);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let mut phone = Self::empty(window, cx);
        phone.platform = Some(platform);
        phone.restore_login(cx);
        phone
    }

    pub fn new(example: Example, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut phone = Self::empty(window, cx);
        phone.example = example;
        phone.preview(window, cx);
        phone
    }

    fn empty(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.observe_window_activation(window, |s, w, cx| {
            if w.is_window_active() {
                if let Some(live) = &s.live {
                    live.resume();
                } else if s.page == Page::Sessions && s.job.is_none() {
                    s.refresh(cx);
                }
            } else if let Some(live) = &mut s.live {
                // A backgrounded phone may not get another paint before suspension.
                live.blur();
            }
            cx.notify();
        })
        .detach();
        let address = cx.new(|cx| {
            TextBoxState::new(cx)
                .rows(1)
                .soft_wrap(false)
                .placeholder("https://outpost.example.com")
                .max_length(2048)
                .size(ComponentSize::Xl)
                .submit_on_enter(true)
        });
        cx.subscribe_in(&address, window, |s, _, event: &TextBoxEvent, w, cx| {
            if s.page != Page::Welcome {
                return;
            }
            match event {
                TextBoxEvent::Submit(_) => s.connect(w, cx),
                // The software keyboard can deliver Return as inserted text.
                TextBoxEvent::Change(value) if value.ends_with(['\r', '\n']) => {
                    let address = value.trim().to_owned();
                    s.address
                        .update(cx, |edit, cx| edit.set_value_silent(address, cx));
                    s.connect(w, cx);
                }
                _ => {}
            }
        })
        .detach();
        let filter = cx.new(|cx| {
            InputState::new(cx)
                .leading_icon(LucideIcon::Search)
                .clearable(true)
                .placeholder("Search sessions")
                .size(ComponentSize::Lg)
        });
        cx.observe(&filter, |_, _, cx| cx.notify()).detach();
        let draft = Self::new_editor(true, cx);
        Self {
            platform: None,
            remember: false,
            storing: false,
            keyboard_inset: px(0.),
            page: Page::Welcome,
            address,
            filter,
            account: None,
            signing_in: None,
            catalogue: Catalogue::default(),
            creation: None,
            selected: None,
            job: None,
            notice: None,
            live: None,
            stream: None,
            screen: Screen::default(),
            viewport: Viewport::default(),
            grid: None,
            zoom: Zoom::default(),
            example: Example::Compact,
            frame: 0,
            playback: None,
            logo: decode(
                "image/png",
                include_bytes!("../../../public/apple-touch-icon.png"),
            )
            .expect("bundled PNG"),
            images: HashMap::new(),
            focus,
            draft,
            drafts: HashMap::new(),
            interrupted_scroll: None,
            tool: Tool::None,
            inspection: Default::default(),
            query: Self::search_field(window, cx),
            search_update: None,
        }
    }

    fn preview(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.page = Page::Preview;
        self.notice = None;
        self.screen.viewer = self.example.open();
        for frame in self.example.frames() {
            self.screen.viewer.output(frame.as_bytes());
        }
        self.screen.ready = true;
        self.frame = self.example.frames().len();
        self.draft = Self::new_editor(false, cx);
        self.reset_view();
        cx.notify();
    }
    fn reset_view(&mut self) {
        self.viewport = Viewport::default();
        self.grid = None;
        self.zoom = Zoom::default();
    }
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.screen.viewer = self.example.open();
        self.viewport = Viewport::default();
        self.frame = 0;
        let frames = self.example.frames();
        self.playback = Some(cx.spawn(async move |this, cx| {
            for &frame in frames {
                cx.background_executor()
                    .timer(Duration::from_millis(340))
                    .await;
                if this
                    .update(cx, |phone, cx| {
                        phone.screen.viewer.output(frame.as_bytes());
                        phone.frame += 1;
                        phone.output_changed(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }
}

impl Render for Phone {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let insets = w.insets();
        let mut edges = insets.effective();
        edges.bottom = edges.bottom.max(self.keyboard_inset);
        let height = w.viewport_size().height - edges.top - edges.bottom;
        let composing = self.tool == Tool::Compose;
        let compact = composing && height <= px(260.);
        // Wait for the actual keyboard inset before reclaiming vertical padding.
        // Otherwise opening a draft resizes the PTY once before the IME arrives.
        let tight = compact || edges.bottom > insets.safe_area.bottom;
        let root = div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BLACK))
            .pt(edges.top)
            .pl(edges.left)
            .pr(edges.right)
            .pb(edges.bottom)
            .text_color(rgb(TEXT))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                if s.tool == Tool::Keys && e.keystroke.key != "escape" {
                    s.send_key(&e.keystroke, cx);
                    cx.stop_propagation();
                } else if e.keystroke.key == "escape" {
                    if s.tool != Tool::None {
                        s.set_tool(Tool::None, w, cx);
                    } else if s.page == Page::New {
                        s.cancel_creation(w, cx);
                    } else if s.page == Page::Terminal || s.page == Page::Preview {
                        s.back(w, cx);
                    } else {
                        s.dismiss_keyboard(w, cx);
                    }
                    cx.stop_propagation();
                }
            }));
        match self.page {
            Page::Welcome => root.child(self.welcome(height, cx)),
            Page::Sessions => root.child(self.sessions(cx)),
            Page::New => root.child(self.new_session(cx)),
            Page::Preview | Page::Terminal => {
                let action = self
                    .live
                    .as_ref()
                    .map(|l| l.status)
                    .filter(|s| matches!(s, Status::Stopped | Status::UpdateRequired));
                let message = self
                    .notice
                    .clone()
                    .or_else(|| self.live.as_ref()?.message.clone());
                root.bg(rgb(PANEL))
                    .when(self.tool == Tool::Find, |s| s.child(self.search_bar(cx)))
                    .when(self.tool != Tool::Find && !compact, |s| {
                        s.child(self.header(w.viewport_size().width - edges.left - edges.right, cx))
                    })
                    .when_some(message, |s, msg| s.child(self.banner(msg, cx)))
                    .when(self.screen.ready || action.is_none(), |s| {
                        s.child(self.terminal(tight, cx))
                    })
                    .when_some(action, |s, status| {
                        s.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!self.screen.ready, |s| s.flex_1())
                                .child(self.connection_action(status, cx)),
                        )
                    })
                    .child(div().h(px(1.)).flex_shrink_0().bg(rgb(BORDER)).when(
                        self.page == Page::Preview && self.frame < self.example.frames().len(),
                        |s| {
                            s.child(
                                div()
                                    .h_full()
                                    .w(relative(
                                        self.frame as f32 / self.example.frames().len() as f32,
                                    ))
                                    .bg(rgb(TEXT)),
                            )
                        },
                    ))
                    .when(composing, |s| s.child(self.editor(cx)))
                    .when(self.tool == Tool::Select, |s| {
                        s.child(self.selection_bar(cx))
                    })
                    .when(self.tool == Tool::Keys, |s| s.child(self.keys(cx)))
                    .when(
                        self.screen.ready && !matches!(self.tool, Tool::Compose | Tool::Select),
                        |s| {
                            s.child(
                                self.toolbar(
                                    w.viewport_size().width - edges.left - edges.right,
                                    cx,
                                ),
                            )
                        },
                    )
            }
        }
    }
}

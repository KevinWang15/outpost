//! Phone navigation, terminal chrome and replay controls. The platform only
//! launches this view and forwards browser callbacks.
mod alert_settings;
mod alerts;
mod chrome;
mod composer;
pub use composer::{Composer, Draft};
mod connection;
mod controls;
mod create;
#[cfg(any(feature = "ui-tests", target_family = "wasm"))]
mod demo;
mod dictation;
pub use dictation::{SpeechCommand, SpeechEvent};
mod direct;
mod files;
mod form;
use form::Fields;
mod health;
mod home;
mod input;
mod keyboard;
mod login;
mod menu;
mod todo;
mod transfer;
use menu::Confirm;
mod preferences;
mod profiles;
mod scroll;
mod sessions;
mod terminal;
mod tools;
#[cfg(all(feature = "ui-tests", any(target_os = "macos", target_os = "linux")))]
mod ui_tests;
use tools::Tool;
#[cfg(all(feature = "ui-tests", any(target_os = "macos", target_os = "linux")))]
pub use ui_tests::exercise_alerts;

use crate::{
    account::{Account, Catalogue, SignIn},
    live::{Live, Screen, Status},
    replay::Example,
    viewport::{Viewport, Zoom},
};
use gpui::{
    components::{
        ActiveTheme, ComponentSize, InputState, TextBoxEvent, TextBoxState, Theme, init_components,
        mobile,
    },
    icons::{LucideIcon, lucide_icon},
    prelude::*,
    *,
};
use outpost_client::{auth::SessionChoice, panes::StartPolicy};
use outpost_terminal_view::paint::{FAMILY, Grid, decode};
use std::{collections::HashMap, sync::Arc, time::Duration};

const BLACK: u32 = 0x0c0c0c;
const PANEL: u32 = 0x111111;
const SURFACE: u32 = 0x191919;
const BORDER: u32 = 0x242424;
const STROKE: u32 = 0x303030;
const TEXT: u32 = 0xe6e6e6;
const MUTED: u32 = 0xa3a3a3;
const WHITE: u32 = 0xffffff;
type Bitmap = (Arc<RenderImage>, f32, f32);

pub fn init(cx: &mut App) {
    init_components(cx);
    let mut theme = outpost_native_ui::dark_theme(FAMILY);
    #[cfg(target_os = "android")]
    if cx
        .text_system()
        .all_font_names()
        .iter()
        .any(|name| name == "Source Sans Pro")
    {
        theme.font_family = Some("Source Sans Pro".into());
    }
    theme.radius_md = px(13.);
    theme.surface = rgb(SURFACE).into();
    theme.border = rgb(BORDER).into();
    theme.muted_foreground = rgb(MUTED).into();
    theme.input_bg = rgb(SURFACE).into();
    theme.input_border = rgb(STROKE).into();
    theme.ring = rgb(MUTED).into();
    theme.placeholder = rgb(0x929292).into();
    Theme::set_global(theme, cx);
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Page {
    Welcome,
    Sessions,
    Alerts { from_accounts: bool },
    Accounts,
    Preferences,
    Profiles,
    Health,
    New,
    Menu,
    Switch,
    Files,
    Todo,
    Confirm(Confirm),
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

/// System pickers stage copies in a private directory for the lifetime of a transfer.
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Document {
    Import = 0,
    Export = 1,
    Clipboard = 2,
}
pub type DocumentTask = Task<Result<Option<String>, String>>;

#[derive(Clone, Copy)]
pub struct PlatformHooks {
    pub login_store: Option<fn(LoginOperation, &mut App) -> LoginTask>,
    pub open: fn(&str, &mut App) -> bool,
    pub dismiss: fn(),
    pub settings: fn(Option<u16>) -> u16,
    pub chime: fn(),
    pub show_keyboard: fn(&Window),
    pub storage: fn() -> Option<std::path::PathBuf>,
    pub document: Option<fn(Document, String, &mut App) -> DocumentTask>,
}

/// Events arriving on a platform thread. Insets are in logical pixels and
/// describe only occlusion of the Rust surface, never the full display.
pub enum PlatformEvent {
    OpenUrl(String),
    KeyboardInset { bottom: f32, visible: bool },
}

pub struct Phone {
    bottom_inset: Option<(Pixels, bool)>,
    platform: Option<PlatformHooks>,
    remember: bool,
    storing: bool,
    page: Page,
    address: Entity<TextBoxState>,
    filter: Entity<InputState>,
    session_actions: mobile::SwipeGroup,
    account: Option<Arc<Account>>,
    logins: login::Logins,
    signing_in: Option<SignIn>,
    catalogue: Catalogue,
    foreground: bool,
    alerts: alerts::Foreground,
    creation: Option<create::Form>,
    todo: Option<todo::Notes>,
    files: files::Browser,
    preferences: preferences::TerminalPreferences,
    profiles: Option<profiles::Manager>,
    health: Option<outpost_client::health::ServerHealth>,
    waiting: Option<String>,
    link: Option<String>,
    draft_active: bool,
    selected: Option<SessionChoice>,
    job: Option<Task<()>>,
    notice: Option<String>,
    live: Option<Live>,
    stream: Option<Task<()>>,
    screen: Screen,
    viewport: Viewport,
    resize_timer: Option<Task<()>>,
    grid: Option<Grid>,
    zoom: Zoom,
    example: Example,
    frame: usize,
    playback: Option<Task<()>>,
    logo: Bitmap,
    images: HashMap<String, terminal::ImageState>,
    focus: FocusHandle,
    draft: Entity<TextBoxState>,
    editor: composer::Editor,
    dictation: dictation::Dictation,
    drafts: HashMap<String, (String, bool)>,
    wheel: scroll::Wheel,
    interrupted_scroll: Option<(Point<Pixels>, web_time::Instant)>,
    tool: Tool,
    keyboard: keyboard::Keyboard,
    ime: direct::TerminalInput,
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
                        PlatformEvent::KeyboardInset { bottom, visible } => {
                            s.bottom_inset = Some((px(bottom), visible));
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
        let bits = (platform.settings)(None);
        phone.alerts.activity.preferences = crate::activity::Preferences::load(bits as u8);
        phone.preferences = preferences::TerminalPreferences::load(bits);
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
            s.foreground = w.is_window_active();
            if s.foreground {
                s.watch_activity(cx);
                if let Some(live) = &s.live {
                    live.resume();
                }
            } else {
                s.alerts.pause();
                s.keyboard = Default::default();
                if let Some(live) = &mut s.live {
                    live.blur();
                }
            }
            cx.notify();
        })
        .detach();
        let address = cx.new(|cx| {
            TextBoxState::new(cx)
                .rows(1)
                .soft_wrap(false)
                .placeholder("outpost.example.com")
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
            bottom_inset: None,
            page: Page::Welcome,
            address,
            filter,
            session_actions: Default::default(),
            account: None,
            logins: Default::default(),
            signing_in: None,
            catalogue: Catalogue::default(),
            foreground: window.is_window_active(),
            alerts: Default::default(),
            creation: None,
            todo: None,
            files: Default::default(),
            preferences: Default::default(),
            profiles: None,
            health: None,
            waiting: None,
            link: None,
            draft_active: false,
            selected: None,
            job: None,
            notice: None,
            live: None,
            stream: None,
            screen: Screen::default(),
            viewport: Viewport::default(),
            resize_timer: None,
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
            editor: Default::default(),
            dictation: Default::default(),
            drafts: HashMap::new(),
            wheel: Default::default(),
            interrupted_scroll: None,
            tool: Tool::None,
            keyboard: Default::default(),
            ime: Default::default(),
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
        self.wheel = Default::default();
        self.resize_timer = None;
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
        // Android reports the actual overlap of its native surface, including
        // the navigation bar. The platform's cached content rect may be older.
        let keyboard_visible = if let Some((bottom, visible)) = self.bottom_inset {
            edges.bottom = bottom;
            visible
        } else {
            insets.ime.bottom > px(0.)
        };
        let height = w.viewport_size().height - edges.top - edges.bottom;
        let composing = self.tool == Tool::Compose;
        let direct = self.tool == Tool::Direct;
        let keys = self.tool == Tool::Keys;
        let compact = ((composing || direct) && height <= px(260.)) || (keys && height <= px(400.));
        // Wait for the actual keyboard inset before reclaiming vertical padding.
        // Otherwise opening a draft resizes the PTY once before the IME arrives.
        let tight = compact || edges.bottom > insets.safe_area.bottom;
        let root = div()
            .track_focus(&self.focus)
            .when_some(cx.theme().font_family.clone(), |d, family| {
                d.font_family(family)
            })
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
                if s.shortcut(&e.keystroke, w, cx) {
                    cx.stop_propagation();
                } else if matches!(s.tool, Tool::Direct | Tool::Keys | Tool::None)
                    && e.keystroke.key != "escape"
                    && !e.prefer_character_input
                    && s.can_type()
                {
                    w.prevent_default();
                    s.send_key(&e.keystroke, cx);
                    cx.stop_propagation();
                } else if e.keystroke.key == "escape" {
                    if s.tool != Tool::None {
                        s.set_tool(Tool::None, w, cx);
                    } else if s.page == Page::Welcome && s.account.is_some() {
                        s.cancel_add_account(w, cx);
                    } else if s.page == Page::Health {
                        s.close_health(w, cx);
                    } else if s.page == Page::Profiles {
                        s.close_profiles(w, cx);
                    } else if s.page == Page::Preferences {
                        s.close_preferences(w, cx);
                    } else if matches!(s.page, Page::Alerts { .. } | Page::Accounts) {
                        s.close_settings(w, cx);
                    } else if matches!(
                        s.page,
                        Page::Menu | Page::Switch | Page::Files | Page::Todo | Page::Confirm(_)
                    ) {
                        s.close_panel(w, cx);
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
            Page::Sessions => {
                let searching =
                    keyboard_visible && self.filter.read(cx).focus_handle(cx).is_focused(w);
                root.child(self.sessions(
                    w.viewport_size().width - edges.left - edges.right,
                    height,
                    searching,
                    cx,
                ))
            }
            Page::Alerts { .. } => root.child(self.alert_settings(cx)),
            Page::Accounts => root.child(self.accounts_view(cx)),
            Page::Health => root.child(self.health_view(cx)),
            Page::Profiles => root.child(self.profiles_view(keyboard_visible, cx)),
            Page::Preferences => root.child(
                self.terminal_preferences(w.viewport_size().width - edges.left - edges.right, cx),
            ),
            Page::New => root.child(self.new_session(keyboard_visible, cx)),
            Page::Switch => root.child(self.switch_view(cx)),
            Page::Files => root.child(self.file_view(cx)),
            Page::Menu => root.child(self.session_menu(cx)),
            Page::Todo => root.child(self.notes_view(keyboard_visible, cx)),
            Page::Confirm(action) => root.child(self.confirmation(action, cx)),
            Page::Preview | Page::Terminal => {
                let status = match &self.live {
                    Some(live) => live.status.clone(),
                    None if self.page == Page::Preview => Status::Online,
                    None if self.job.is_some() => Status::Connecting,
                    None => Status::Closed(self.notice.clone().unwrap_or_default()),
                };
                let message = if self.live.is_none() && matches!(status, Status::Closed(_)) {
                    None // The failed launch is already explained in the recovery card.
                } else {
                    self.notice
                        .clone()
                        .or_else(|| self.live.as_ref()?.message.clone())
                };
                root.relative()
                    .bg(rgb(PANEL))
                    .when(self.tool == Tool::Find, |s| s.child(self.search_bar(cx)))
                    .when(self.tool != Tool::Find && !compact, |s| {
                        s.child(self.header(
                            w.viewport_size().width - edges.left - edges.right,
                            &status,
                            cx,
                        ))
                    })
                    .when_some(self.waiting.clone(), |d, label| {
                        d.child(
                            controls::row("deliver", LucideIcon::Send, label)
                                .bg(rgb(BORDER))
                                .on_click(cx.listener(|s, _, _, _| {
                                    if let Some(live) = &s.live {
                                        live.deliver()
                                    }
                                })),
                        )
                    })
                    .when_some(self.link.clone(), |d, url| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .bg(rgb(BORDER))
                                .child(
                                    controls::row(
                                        "open-link",
                                        LucideIcon::ExternalLink,
                                        url.clone(),
                                    )
                                    .flex_1()
                                    .min_w_0()
                                    .on_click(cx.listener(
                                        move |s, _, _, cx| {
                                            if let Some(platform) = s.platform
                                                && (platform.open)(&url, cx)
                                            {
                                                s.link = None;
                                                cx.notify();
                                            }
                                        },
                                    )),
                                )
                                .child(self.button(
                                    "dismiss-url",
                                    LucideIcon::X,
                                    "Dismiss link",
                                    |s, _, cx| {
                                        s.link = None;
                                        cx.notify()
                                    },
                                    cx,
                                )),
                        )
                    })
                    .when_some(message, |s, msg| s.child(self.banner(msg, cx)))
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .child(self.terminal(tight, cx))
                            .children(self.connection_overlay(status, height < px(390.), cx)),
                    )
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
                    .when(direct, |s| s.child(self.direct_bar(cx)))
                    .when(composing, |s| {
                        s.children(self.speech_preview(cx)).child(
                            self.editor(w.viewport_size().width - edges.left - edges.right, cx),
                        )
                    })
                    .when(self.tool == Tool::Select, |s| {
                        s.child(self.selection_bar(cx))
                    })
                    .when(keys, |s| s.child(self.keyboard(height, cx)))
                    .when(
                        self.screen.ready && matches!(self.tool, Tool::None | Tool::Find),
                        |s| {
                            s.child(
                                self.toolbar(
                                    w.viewport_size().width - edges.left - edges.right,
                                    cx,
                                ),
                            )
                        },
                    )
                    .children(self.alert_banner(edges.top, edges.left, edges.right, w, cx))
            }
        }
    }
}

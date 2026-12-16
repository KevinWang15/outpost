//! Phone navigation, terminal chrome and replay controls. The platform only
//! launches this view and forwards browser callbacks.
mod alert_settings;
mod alerts;
mod chat;
mod chrome;
mod editor;
pub use editor::{EditorKind, Layout, NativeEditor, Snapshot};
mod field;
use field::Field;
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
mod history;
mod home;
mod input;
mod keyboard;
mod login;
mod media;
mod menu;
mod navigation;
mod todo;
mod transfer;
use menu::Confirm;
mod preferences;
mod profiles;
mod reading;
mod recent;
mod scroll;
mod servers;
mod sessions;
mod split;
mod terminal;
mod tools;
#[cfg(all(feature = "ui-tests", any(target_os = "macos", target_os = "linux")))]
mod ui_tests;
use tools::Tool;
#[cfg(all(feature = "ui-tests", any(target_os = "macos", target_os = "linux")))]
pub use ui_tests::{exercise_alerts, exercise_editor};

use crate::{
    account::{Account, Catalogue, SignIn},
    live::{Live, Screen, Status},
    replay::Example,
    viewport::{Viewport, Zoom},
};
use gpui::{
    components::{
        ActiveTheme, ComponentSize, InputEvent, InputState, TextBoxEvent, TextBoxState, Theme,
        init_components, mobile,
    },
    icons::{LucideIcon, lucide_icon},
    prelude::*,
    *,
};
use outpost_client::{auth::SessionChoice, panes::StartPolicy, types::PaneHost};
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
    let caret = Hsla::from(rgb(0x3082e9));
    theme.caret = Some(caret);
    theme.selection = caret.opacity(0.30);
    theme.placeholder = rgb(0x929292).into();
    Theme::set_global(theme, cx);
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Page {
    Welcome,
    Sessions,
    Scope,
    History,
    Chat,
    Alerts { from_accounts: bool },
    Accounts,
    Preferences,
    Profiles,
    Health,
    New,
    Menu,
    Switch,
    Split,
    Files,
    Todo,
    Confirm(Confirm),
    Image,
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
    pub notifications: Option<fn(crate::notifications::Command)>,
    pub login_store: Option<fn(LoginOperation, &mut App) -> LoginTask>,
    pub open: fn(&str, &mut App) -> bool,
    /// Present a sandboxed, in-memory document without the login browser's credentials.
    pub preview_html: Option<fn(&str) -> bool>,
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
    HostRecreated,
    NotificationsDenied,
    Insets {
        edges: Edges<Pixels>,
        keyboard_visible: bool,
    },
}

pub struct Phone {
    second: Option<Entity<Phone>>,
    parent: Option<WeakEntity<Phone>>,
    surface_insets: Option<(Edges<Pixels>, bool)>,
    platform: Option<PlatformHooks>,
    remember: bool,
    storing: bool,
    page: Page,
    address: Field<InputState>,
    catalogue_list: sessions::List,
    switcher: sessions::List,
    session_actions: mobile::SwipeGroup,
    account: Option<Arc<Account>>,
    logins: login::Logins,
    signing_in: Option<SignIn>,
    catalogue: Catalogue,
    foreground: bool,
    alerts: alerts::Foreground,
    notifications: crate::notifications::Local,
    creation: Option<create::Form>,
    todo: Option<todo::Notes>,
    files: files::Browser,
    preferences: preferences::TerminalPreferences,
    profiles: Option<profiles::Manager>,
    chat: chat::Chats,
    history: history::History,
    health: Option<outpost_client::health::ServerHealth>,
    waiting: Option<String>,
    link: Option<String>,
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
    photo: Option<media::Photo>,
    images: HashMap<String, terminal::ImageState>,
    focus: FocusHandle,
    draft: Entity<TextBoxState>,
    editor: editor::Editor,
    dictation: dictation::Dictation,
    recent: recent::Recent,
    servers: servers::Servers,
    drafts: HashMap<String, (String, bool)>,
    reading: reading::Reading,
    wheel: scroll::Wheel,
    interrupted_scroll: Option<(Point<Pixels>, web_time::Instant)>,
    tool: Tool,
    keyboard: keyboard::Keyboard,
    ime: direct::TerminalInput,
    inspection: crate::inspection::Inspection,
    query: Field<InputState>,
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
                        PlatformEvent::NotificationsDenied => {
                            s.notifications.enabled = false;
                            s.notifications.denied = true;
                            if !s.foreground {
                                s.pause_activity();
                            }
                            s.persist_preferences();
                            cx.notify();
                        }
                        PlatformEvent::HostRecreated => {
                            // The new Activity needs its own native control even
                            // when the field and its bounds have not changed.
                            s.close_editor(cx);
                            cx.notify();
                        }
                        PlatformEvent::OpenUrl(link) => {
                            s.login_callback(&link, platform.dismiss, cx)
                        }
                        PlatformEvent::Insets {
                            edges,
                            keyboard_visible,
                        } => {
                            s.surface_insets = Some((edges, keyboard_visible));
                            if let Some(peer) = &s.second {
                                peer.update(cx, |peer, cx| {
                                    peer.surface_insets = s.surface_insets;
                                    cx.notify()
                                });
                            }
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
        phone.notifications.deliver = platform.notifications;
        phone.notifications.enabled = bits & crate::notifications::Local::BIT != 0;
        phone.notifications.clear();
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
                s.notifications.clear();
                s.watch_activity(cx);
                if let Some(live) = &s.live {
                    live.resume();
                }
            } else {
                s.flush_recent(cx);
                if s.notifications.active() && !s.alerts.activity.preferences.muted {
                    s.alerts.clear_banners();
                } else {
                    s.pause_activity();
                }
                s.keyboard = Default::default();
                if let Some(live) = &mut s.live {
                    live.blur();
                }
            }
            cx.notify();
        })
        .detach();
        let address = cx.new(|cx| {
            InputState::new(cx)
                .placeholder(field::ADDRESS_HINT)
                .max_length(2048)
                .size(ComponentSize::Xl)
        });
        cx.subscribe_in(&address, window, |s, _, event: &InputEvent, w, cx| {
            if s.page == Page::Welcome && matches!(event, InputEvent::Submit(_)) {
                s.connect(w, cx);
            }
        })
        .detach();
        let draft = Self::new_editor(true, cx);
        Self {
            second: None,
            parent: None,
            platform: None,
            remember: false,
            storing: false,
            surface_insets: None,
            page: Page::Welcome,
            address: Field::new(address, field::ADDRESS_HINT, EditorKind::Address, 1),
            catalogue_list: sessions::List::new(window, cx),
            switcher: sessions::List::new(window, cx),
            session_actions: Default::default(),
            account: None,
            logins: Default::default(),
            signing_in: None,
            catalogue: Catalogue::default(),
            foreground: window.is_window_active(),
            alerts: Default::default(),
            notifications: Default::default(),
            creation: None,
            todo: None,
            files: Default::default(),
            preferences: Default::default(),
            profiles: None,
            chat: Default::default(),
            history: Default::default(),
            health: None,
            waiting: None,
            link: None,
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
            photo: None,
            images: HashMap::new(),
            focus,
            draft,
            editor: Default::default(),
            dictation: Default::default(),
            recent: Default::default(),
            servers: Default::default(),
            drafts: HashMap::new(),
            reading: Default::default(),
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
        self.reading = Default::default();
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
        let (mut edges, keyboard_visible) = self.surface_insets.unwrap_or_else(|| {
            let insets = w.insets();
            (insets.effective(), insets.ime.bottom > px(0.))
        });
        let mut width = w.viewport_size().width;
        if self.second.is_some() && width < px(split::MIN_WIDTH) {
            self.close_second(cx);
        }
        if self.second.is_some() || self.parent.is_some() {
            width = (width - px(1.)) * 0.5;
            if self.parent.is_some() {
                edges.left = px(0.)
            } else {
                edges.right = px(0.)
            }
        }
        let height = w.viewport_size().height - edges.top;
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
            .text_color(rgb(TEXT))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                let key = &e.keystroke;
                // With direct input focused, the browser delivers the actual
                // clipboard contents to Phone::paste after keydown.
                #[cfg(target_family = "wasm")]
                if s.tool == Tool::Direct
                    && !key.modifiers.alt
                    && ((key.key == "v" && (key.modifiers.control || key.modifiers.platform))
                        || (key.key == "insert" && key.modifiers.shift))
                {
                    return;
                }
                if s.shortcut(key, w, cx) {
                    cx.stop_propagation();
                } else if matches!(s.tool, Tool::Direct | Tool::Keys | Tool::None)
                    && key.key != "escape"
                    && !e.prefer_character_input
                    && s.can_type()
                {
                    w.prevent_default();
                    s.send_key(key, cx);
                    cx.stop_propagation();
                } else if key.key == "escape" {
                    s.navigate_back(w, cx);
                    cx.stop_propagation();
                }
            }));
        let size = size(width - edges.left - edges.right, height);
        let content = self.page_view(self.page, size, edges.bottom, keyboard_visible, w, cx);
        let root = root
            .relative()
            .child(self.navigation(content, edges.bottom, cx))
            .when(self.editor.native.is_some(), |d| {
                d.child(self.finish_editor(cx))
            })
            .when(matches!(self.page, Page::Terminal | Page::Preview), |d| {
                d.children(self.alert_banner(edges.top, edges.left, edges.right, w, cx))
            });
        if let Some(peer) = &self.second {
            div()
                .size_full()
                .flex()
                .gap(px(1.))
                .bg(rgb(STROKE))
                .child(root.flex_1().min_w_0().overflow_hidden())
                .child(
                    div()
                        .id("second-pane")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_hidden()
                        .child(peer.clone())
                        .into_any_element(),
                )
        } else {
            root
        }
    }
}

impl Phone {
    fn page_view(
        &self,
        page: Page,
        size: Size<Pixels>,
        bottom: Pixels,
        keyboard_visible: bool,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let width = size.width;
        let height = size.height - bottom;
        let root = div().size_full().flex().flex_col().bg(rgb(BLACK));
        // Let the account bar paint all the way to the home indicator. Keyboard
        // occlusion and other pages still reserve the full bottom inset.
        let bar_inset = if page == Page::Sessions && !keyboard_visible {
            bottom
        } else {
            px(0.)
        };
        let root = root.pb(bottom - bar_inset);
        match page {
            Page::Welcome => root.child(self.welcome(height, cx)),
            Page::Sessions => {
                let searching = keyboard_visible
                    && self
                        .catalogue_list
                        .filter
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(w);
                root.child(self.sessions(width, height, searching, bar_inset, cx))
            }
            Page::Alerts { .. } => root.child(self.alert_settings(cx)),
            Page::Chat => root.child(self.chat_view(keyboard_visible, cx)),
            Page::History => root.child(self.history_view(height, keyboard_visible, cx)),
            Page::Scope => root.child(self.scope_view(cx)),
            Page::Accounts => root.child(self.accounts_view(cx)),
            Page::Health => root.child(self.health_view(cx)),
            Page::Profiles => root.child(self.profiles_view(keyboard_visible, cx)),
            Page::Preferences => root.child(self.terminal_preferences(width, cx)),
            Page::New => root.child(self.new_session(keyboard_visible, cx)),
            Page::Switch | Page::Split => root.child(self.switch_view(keyboard_visible, cx)),
            Page::Image => root.child(self.photo_view(cx)),
            Page::Files => root.child(self.file_view(cx)),
            Page::Menu => root.child(self.session_menu(width, cx)),
            Page::Todo => root.child(self.notes_view(keyboard_visible, cx)),
            Page::Confirm(action) => root.child(self.confirmation(action, cx)),
            Page::Preview | Page::Terminal => {
                let composing = self.tool == Tool::Compose;
                let direct = self.tool == Tool::Direct;
                let keys = self.tool == Tool::Keys;
                let compact =
                    ((composing || direct) && height <= px(260.)) || (keys && height <= px(400.));
                // Don't resize the PTY until the IME actually takes space.
                let safe = w.insets().safe_area;
                let tight = compact || height < w.viewport_size().height - safe.top - safe.bottom;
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
                        s.child(self.header(width, &status, cx))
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
                        s.children(self.speech_preview(cx)).child(self.editor(cx))
                    })
                    .when(self.tool == Tool::Select, |s| {
                        s.child(self.selection_bar(cx))
                    })
                    .when(keys, |s| s.child(self.keyboard(height, cx)))
                    .when(
                        self.screen.ready && matches!(self.tool, Tool::None | Tool::Find),
                        |s| s.child(self.toolbar(width, cx)),
                    )
            }
        }
    }
}

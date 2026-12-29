//! Floating desktop notifications for agent attention and completed file saves.
//!
//! Each alert opens in its own non-activating, always-on-top OS popup window via GPUI's
//! [`NativeToastManager`], stacked upwards from the primary display's bottom-right visible
//! work area. Dragging a card frees its slot while keeping the alert live.
use crate::{
    layout::Id,
    prefs::{NotificationLevel, Preferences},
    sound,
    workspace::Workspace,
};
use gpui::{
    components::{
        ANIM_NORMAL, ActivityState, NativeToastManager, NativeToastOptions, ToastItem,
        ToastPosition, UrgentAlertAction, UrgentAlertStyle as GpuiUrgentAlertStyle, activity_badge,
        urgent_alert,
    },
    icons::{Icon, IconSize, LucideIcon},
    prelude::*,
    *,
};
use outpost_protocol::activity::UrgentAlertStyle;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::Duration,
};

const ALERT_WIDTH: f32 = 368.0;
const ALERT_HEIGHT: f32 = 84.0;
const TRANSIENT_DURATION: Duration = Duration::from_secs(8);
const MAX_VISIBLE_ALERTS: usize = 5;
const MAX_VISIBLE_URGENT_ALERTS: usize = 4;

/// Where clicking an alert toast navigates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlertTarget {
    /// An already-open pane in a specific Workspace window.
    Pane {
        window: WindowHandle<Workspace>,
        pane_id: Id,
    },
    /// A remote session (open in some Workspace window, or opened on demand via `openSession`).
    Session {
        session_key: String,
        origin: String,
        target_id: String,
        session_id: String,
        name: String,
    },
    /// Settings preview toast: clicking simply dismisses it.
    Preview,
}

/// Content and routing metadata for one agent attention alert.
#[derive(Clone, Debug)]
pub struct AlertPayload {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub state: ActivityState,
    pub target: AlertTarget,
    /// Deduplication token: re-receiving the same signature refreshes text without re-chiming.
    pub signature: String,
}

/// Content and routing metadata for one strong, screen-interrupting agent alert (`alert_user`).
#[derive(Clone, Debug)]
pub struct StrongAlertPayload {
    pub id: String,
    pub style: UrgentAlertStyle,
    pub badge: Option<String>,
    pub title: String,
    pub message: String,
    pub metadata: Option<String>,
    pub url: Option<String>,
    pub action_label: Option<String>,
    pub target: AlertTarget,
}

struct TrackedAlert {
    toast_id: u64,
    signature: String,
}

/// Floating toasts use a bottom-right stack for normal agent alerts and a dedicated
/// center / top-center manager for urgent `alert_user` notifications.
pub struct AlertManager {
    manager: NativeToastManager,
    urgent: NativeToastManager,
    by_key: HashMap<String, TrackedAlert>,
    by_id: HashMap<u64, String>,
    /// Last triggered signature per key so manually dismissing a toast does not re-pop
    /// on unrelated pane updates until the condition clears or a new alert occurs.
    last_sig: HashMap<String, String>,
    /// Deduplication set for delivered urgent alert IDs so reconnects never replay alarms.
    seen_urgent_ids: HashSet<String>,
    next_id: u64,
}

impl Global for AlertManager {}

impl AlertManager {
    pub fn init(cx: &mut App) {
        if cx.has_global::<Self>() {
            return;
        }
        let manager = NativeToastManager::new();
        manager
            .position(ToastPosition::BottomRight)
            .max_visible(MAX_VISIBLE_ALERTS)
            .auto_dismiss(Some(TRANSIENT_DURATION))
            .margin(px(18.))
            .gap(px(4.));
        manager.on_dismiss(|toast_id, cx| {
            if cx.has_global::<Self>() {
                let alerts = cx.global_mut::<Self>();
                if let Some(key) = alerts.by_id.remove(&toast_id)
                    && alerts
                        .by_key
                        .get(&key)
                        .is_some_and(|entry| entry.toast_id == toast_id)
                {
                    alerts.by_key.remove(&key);
                }
            }
        });
        let urgent = NativeToastManager::new();
        urgent
            .position(ToastPosition::TopCenter)
            .max_visible(MAX_VISIBLE_URGENT_ALERTS)
            .auto_dismiss(None)
            .margin(px(28.))
            .gap(px(10.));
        cx.set_global(Self {
            manager,
            urgent,
            by_key: HashMap::new(),
            by_id: HashMap::new(),
            last_sig: HashMap::new(),
            seen_urgent_ids: HashSet::new(),
            next_id: 1,
        });
    }

    fn next_toast(cx: &mut App) -> (NativeToastManager, u64) {
        let this = cx.global_mut::<Self>();
        let id = this.next_id;
        this.next_id = id.wrapping_add(1).max(1);
        (this.manager.clone(), id)
    }

    fn next_urgent_toast(cx: &mut App) -> (NativeToastManager, u64) {
        let this = cx.global_mut::<Self>();
        let id = this.next_id;
        this.next_id = id.wrapping_add(1).max(1);
        (this.urgent.clone(), id)
    }

    /// A save confirmation is temporary, silent, and independent of any pending agent alert.
    pub fn file_saved(path: &Path, cx: &mut App) -> bool {
        Self::init(cx);
        let (manager, id) = Self::next_toast(cx);
        let dismiss = manager.clone();
        let path = path.to_owned();
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let toast = ToastItem::new(id, "File saved")
            .draggable(true)
            .success()
            .description(name)
            .action("Show file", move |window, cx| {
                dismiss.detach(id, cx);
                window.remove_window();
                cx.reveal_path(&path);
            });
        manager.push(toast, None, cx).is_ok()
    }

    /// Surface an "agent needs you" alert according to the user's configured notification level.
    pub fn notify(payload: AlertPayload, prefs: &Preferences, cx: &mut App) {
        Self::init(cx);
        let level = prefs.notifications;
        if level == NotificationLevel::Off {
            return;
        }

        // If this exact alert signature was already presented (and possibly dismissed by the user),
        // don't re-pop or re-chime on unrelated updates.
        let (already_seen, existing) = {
            let this = cx.global::<Self>();
            let seen = this
                .last_sig
                .get(&payload.key)
                .is_some_and(|sig| *sig == payload.signature);
            let open = this.by_key.get(&payload.key).map(|e| {
                (
                    e.toast_id,
                    e.signature == payload.signature,
                    this.manager.contains(e.toast_id),
                )
            });
            (seen, open)
        };
        if already_seen && !matches!(existing, Some((_, _, true))) && payload.target != AlertTarget::Preview {
            return;
        }

        // Request OS taskbar attention for the owning Workspace window (non-focus-stealing).
        if let AlertTarget::Pane { window, .. } = &payload.target {
            let _ = window.update(cx, |_, w, _| w.request_attention());
        } else if let Some(w) = workspace_windows(cx).into_iter().next() {
            let _ = w.update(cx, |_, w, _| w.request_attention());
        }

        if level == NotificationLevel::Quiet {
            if !already_seen {
                cx.global_mut::<Self>()
                    .last_sig
                    .insert(payload.key.clone(), payload.signature.clone());
                if prefs.sound {
                    sound::play_attention_bell();
                }
            }
            return;
        }

        let auto_dismiss = match level {
            NotificationLevel::Persistent => None,
            NotificationLevel::Transient => Some(TRANSIENT_DURATION),
            NotificationLevel::Quiet | NotificationLevel::Off => return,
        };

        let should_chime = match existing {
            Some((_, same_sig, true)) => !same_sig,
            _ => !already_seen || payload.target == AlertTarget::Preview,
        };

        if let Some((toast_id, _, true)) = existing {
            let manager = cx.global::<Self>().manager.clone();
            let updated_title = payload.title.clone();
            let updated_subtitle = payload.subtitle.clone();
            let updated_state = payload.state;
            let updated_target = payload.target.clone();
            let updated = manager.update_view::<AgentAlertView>(toast_id, cx, |view, _, cx| {
                view.title = updated_title.into();
                view.subtitle = updated_subtitle.into();
                view.state = updated_state;
                view.target = updated_target;
                cx.notify();
            });
            if updated {
                let this = cx.global_mut::<Self>();
                if let Some(entry) = this.by_key.get_mut(&payload.key) {
                    entry.signature = payload.signature.clone();
                }
                this.last_sig.insert(payload.key.clone(), payload.signature);
                if prefs.sound && should_chime {
                    sound::play_attention_bell();
                }
                return;
            }
        }

        let (manager, toast_id) = Self::next_toast(cx);

        let options = NativeToastOptions::new(size(px(ALERT_WIDTH), px(ALERT_HEIGHT)))
            .draggable(true)
            .auto_dismiss(auto_dismiss);
        let key = payload.key.clone();
        let manager_for_view = manager.clone();
        let opened = manager.push_view(
            toast_id,
            options,
            move |_, cx| {
                cx.new(|_| AgentAlertView {
                    toast_id,
                    title: payload.title.into(),
                    subtitle: payload.subtitle.into(),
                    state: payload.state,
                    target: payload.target,
                    manager: manager_for_view,
                })
            },
            cx,
        );

        if opened.is_ok() {
            let this = cx.global_mut::<Self>();
            if let Some(old) = this.by_key.insert(
                key.clone(),
                TrackedAlert {
                    toast_id,
                    signature: payload.signature.clone(),
                },
            ) {
                this.by_id.remove(&old.toast_id);
            }
            this.by_id.insert(toast_id, key.clone());
            this.last_sig.insert(key, payload.signature);
            if prefs.sound && should_chime {
                sound::play_attention_bell();
            }
        }
    }

    /// Surface a strong, persistent, non-activating urgent alert (from the `alert_user` MCP tool
    /// or Settings preview). Punches through `Transient`/`Quiet`/`Off` regular notification levels
    /// and is controlled by its own `prefs.strong_notifications` switch.
    pub fn notify_strong(payload: StrongAlertPayload, prefs: &Preferences, cx: &mut App) {
        Self::init(cx);
        let is_preview = payload.target == AlertTarget::Preview;
        if !prefs.strong_notifications && !is_preview {
            return;
        }
        if !is_preview {
            let this = cx.global_mut::<Self>();
            if this.seen_urgent_ids.contains(&payload.id) {
                return;
            }
            if this.seen_urgent_ids.len() >= 1_000 {
                this.seen_urgent_ids.clear();
            }
            this.seen_urgent_ids.insert(payload.id.clone());
        }

        // Low-hanging cross-OS taskbar/dock attention without stealing typing focus.
        if let Some(w) = workspace_windows(cx).into_iter().next() {
            let _ = w.update(cx, |_, w, _| w.request_attention());
        }

        let gpui_style = to_gpui_urgent_style(payload.style);
        let (urgent, toast_id) = Self::next_urgent_toast(cx);
        let options = NativeToastOptions::new(gpui_style.recommended_window_size())
            .position(gpui_style.default_position())
            .draggable(true)
            .auto_dismiss(None);
        let manager_for_view = urgent.clone();
        let style = payload.style;
        let opened = urgent.push_view(
            toast_id,
            options,
            move |_, cx| {
                cx.new(|_| StrongAlertView {
                    toast_id,
                    style: gpui_style,
                    badge: payload.badge.map(|b| SharedString::from(b.to_uppercase())),
                    title: payload.title.into(),
                    message: payload.message.into(),
                    metadata: payload.metadata.map(Into::into),
                    url: payload.url,
                    action_label: payload.action_label.map(Into::into),
                    target: payload.target,
                    manager: manager_for_view,
                    copied_url: false,
                    opened_url: false,
                })
            },
            cx,
        );
        if opened.is_ok() && prefs.sound {
            sound::play_urgent_alert(style);
        }
    }

    /// Clear any active toast AND reset deduplication for `key` (called when the user activates
    /// that pane or the agent resumes working/idle).
    pub fn clear_key(key: &str, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let this = cx.global_mut::<Self>();
        this.last_sig.remove(key);
        let Some(tracked) = this.by_key.remove(key) else {
            return;
        };
        this.by_id.remove(&tracked.toast_id);
        let manager = this.manager.clone();
        manager.dismiss(tracked.toast_id, cx);
    }

    /// Dismiss open regular bottom-right agent toasts (e.g. when switching normal level to Quiet/Off).
    pub fn dismiss_agent_alerts(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let this = cx.global_mut::<Self>();
        this.by_key.clear();
        this.by_id.clear();
        let manager = this.manager.clone();
        manager.dismiss_all(cx);
    }

    /// Dismiss open strong urgent alerts (e.g. when toggling Urgent agent alerts off).
    pub fn dismiss_strong_alerts(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let urgent = cx.global::<Self>().urgent.clone();
        urgent.dismiss_all(cx);
    }

    /// Dismiss all open floating toast and urgent alert windows (e.g. on shutdown).
    pub fn dismiss_all(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let this = cx.global_mut::<Self>();
        this.by_key.clear();
        this.by_id.clear();
        let manager = this.manager.clone();
        let urgent = this.urgent.clone();
        manager.dismiss_all(cx);
        urgent.dismiss_all(cx);
    }

    /// Returns whether a floating toast is currently visible for `key`.
    #[cfg(feature = "ui-tests")]
    pub fn has_key(key: &str, cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|this| {
            this.by_key
                .get(key)
                .is_some_and(|e| this.manager.contains(e.toast_id))
        })
    }

    /// Returns the number of currently active regular floating alert toasts.
    #[cfg(feature = "ui-tests")]
    pub fn active_count(cx: &App) -> usize {
        cx.try_global::<Self>()
            .map_or(0, |this| this.manager.active_count())
    }

    /// Returns the number of currently active strong urgent alert popups.
    #[cfg(feature = "ui-tests")]
    pub fn urgent_active_count(cx: &App) -> usize {
        cx.try_global::<Self>()
            .map_or(0, |this| this.urgent.active_count())
    }

    fn activate_target(target: AlertTarget, cx: &mut App) {
        match target {
            AlertTarget::Preview => {}
            AlertTarget::Pane { window, pane_id } => {
                cx.activate(true);
                let focused = window
                    .update(cx, |ws, w, cx| {
                        w.activate_window();
                        ws.activate_pane_by_id(pane_id, w, cx)
                    })
                    .unwrap_or(false);
                if !focused {
                    // Pane may have been dragged to another window; scan all Workspace windows.
                    for ws_window in workspace_windows(cx) {
                        if ws_window
                            .update(cx, |ws, w, cx| {
                                if ws.has_pane_id(pane_id) {
                                    w.activate_window();
                                    ws.activate_pane_by_id(pane_id, w, cx)
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false)
                        {
                            break;
                        }
                    }
                }
            }
            AlertTarget::Session {
                session_key,
                origin,
                target_id,
                session_id,
                name,
            } => {
                cx.activate(true);
                // First see if the session is already open in any Workspace window.
                for ws_window in workspace_windows(cx) {
                    let found = ws_window
                        .update(cx, |ws, w, cx| {
                            if let Some(pane_id) = ws.pane_id_for_session_key(&session_key, cx) {
                                w.activate_window();
                                ws.activate_pane_by_id(pane_id, w, cx);
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if found {
                        return;
                    }
                }
                // Otherwise open it in the active (or first) Workspace window.
                let dest = cx
                    .active_window()
                    .and_then(|h| h.downcast::<Workspace>())
                    .or_else(|| workspace_windows(cx).into_iter().next());
                if let Some(ws_window) = dest {
                    let _ = ws_window.update(cx, |ws, w, cx| {
                        w.activate_window();
                        ws.open_session_from_alert(&origin, &target_id, &session_id, &name, w, cx);
                    });
                }
            }
        }
    }
}

fn workspace_windows(cx: &App) -> Vec<WindowHandle<Workspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|h| h.downcast::<Workspace>())
        .collect()
}

fn alert_accent(state: ActivityState) -> Rgba {
    match state {
        ActivityState::Error => rgb(0xf87171),
        _ => rgb(0xfbbf24),
    }
}

pub(crate) struct AgentAlertView {
    toast_id: u64,
    title: SharedString,
    subtitle: SharedString,
    state: ActivityState,
    target: AlertTarget,
    manager: NativeToastManager,
}

impl Render for AgentAlertView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let accent = alert_accent(self.state);
        let toast_id = self.toast_id;
        let manager_click = self.manager.clone();
        let manager_close = self.manager.clone();
        let target = self.target.clone();

        div()
            .id(("agent-alert-root", toast_id as usize))
            .size_full()
            .px(px(8.))
            .pt(px(4.))
            .pb(px(8.))
            .bg(transparent_black())
            .child(
                div()
                    .id(("agent-alert-card", toast_id as usize))
                    .size_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .px(px(14.))
                    .py(px(12.))
                    .rounded(px(10.))
                    .bg(rgb(0x161616))
                    .border_1()
                    .border_color(rgb(0x303030))
                    .shadow_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x1e1e1e)).border_color(rgb(0x474747)))
                    .on_click(move |_, window, cx| {
                        manager_click.detach(toast_id, cx);
                        window.remove_window();
                        AlertManager::activate_target(target.clone(), cx);
                    })
                    .child(
                        div()
                            .w(px(3.))
                            .h(px(40.))
                            .flex_none()
                            .rounded_full()
                            .bg(accent),
                    )
                    .child(
                        div()
                            .size(px(30.))
                            .cursor(CursorStyle::OpenHand)
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(rgba(if self.state == ActivityState::Error {
                                0xf871711a
                            } else {
                                0xfbbf241a
                            }))
                            .child(
                                activity_badge(self.state)
                                    .size(px(16.))
                                    .color(accent),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf2f2f2))
                                    .truncate()
                                    .child(self.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(0x9a9a9a))
                                    .truncate()
                                    .child(self.subtitle.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(("agent-alert-dismiss", toast_id as usize))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x2b2b2b)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                manager_close.detach(toast_id, cx);
                                window.remove_window();
                            })
                            .child(
                                Icon::new(LucideIcon::X)
                                    .size(IconSize::Sm)
                                    .color(rgb(0x8a8a8a)),
                            ),
                    ),
            )
            .with_animation(
                ("agent-alert-enter", toast_id as usize),
                Animation::new(ANIM_NORMAL).with_easing(ease_out_quint()),
                |el, delta| el.opacity(delta),
            )
    }
}

fn to_gpui_urgent_style(style: UrgentAlertStyle) -> GpuiUrgentAlertStyle {
    match style {
        UrgentAlertStyle::Incident => GpuiUrgentAlertStyle::Incident,
        UrgentAlertStyle::Approval => GpuiUrgentAlertStyle::Approval,
        UrgentAlertStyle::Warning => GpuiUrgentAlertStyle::Warning,
        UrgentAlertStyle::Spotlight => GpuiUrgentAlertStyle::Spotlight,
    }
}

pub(crate) struct StrongAlertView {
    toast_id: u64,
    style: GpuiUrgentAlertStyle,
    badge: Option<SharedString>,
    title: SharedString,
    message: SharedString,
    metadata: Option<SharedString>,
    url: Option<String>,
    action_label: Option<SharedString>,
    target: AlertTarget,
    manager: NativeToastManager,
    copied_url: bool,
    opened_url: bool,
}

impl Render for StrongAlertView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let toast_id = self.toast_id;
        let manager_dismiss = self.manager.clone();
        let mut card = urgent_alert(
            ("strong-alert", toast_id as usize),
            self.style,
            self.title.clone(),
            self.message.clone(),
        )
        .on_dismiss(move |window, cx| {
            manager_dismiss.detach(toast_id, cx);
            window.remove_window();
        });

        if let Some(badge) = self.badge.clone() {
            card = card.eyebrow(badge);
        }
        if let Some(meta) = self.metadata.clone() {
            card = card.metadata(meta);
        }

        let has_session_target = self.target != AlertTarget::Preview;
        if let Some(url) = self.url.clone() {
            let primary_label: SharedString = if self.opened_url {
                self.action_label
                    .as_ref()
                    .map(|l| SharedString::from(format!("{l} · Opened")))
                    .unwrap_or_else(|| SharedString::from("Opened link"))
            } else {
                self.action_label
                    .clone()
                    .unwrap_or_else(|| SharedString::from("Open link"))
            };
            let url_open = url.clone();
            let this_open = cx.entity().downgrade();
            card = card.primary_action(
                UrgentAlertAction::new(primary_label, move |_, cx| {
                    cx.open_url(&url_open);
                    let _ = this_open.update(cx, |view, cx| {
                        view.opened_url = true;
                        cx.notify();
                    });
                })
                .icon(LucideIcon::ExternalLink),
            );

            let copy_label = if self.copied_url {
                "Copied!"
            } else {
                "Copy link"
            };
            let copy_icon = if self.copied_url {
                LucideIcon::Check
            } else {
                LucideIcon::Copy
            };
            let url_copy = url;
            let this_copy = cx.entity().downgrade();
            card = card.secondary_action(
                UrgentAlertAction::new(copy_label, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(url_copy.clone()));
                    let _ = this_copy.update(cx, |view, cx| {
                        view.copied_url = true;
                        cx.notify();
                    });
                })
                .icon(copy_icon),
            );

            if has_session_target {
                let manager_jump = self.manager.clone();
                let target = self.target.clone();
                card = card.secondary_action(
                    UrgentAlertAction::new("Open session", move |window, cx| {
                        manager_jump.detach(toast_id, cx);
                        window.remove_window();
                        AlertManager::activate_target(target.clone(), cx);
                    })
                    .icon(LucideIcon::Terminal),
                );
            }
        } else if has_session_target {
            let manager_jump = self.manager.clone();
            let target = self.target.clone();
            card = card.primary_action(
                UrgentAlertAction::new("Jump to session", move |window, cx| {
                    manager_jump.detach(toast_id, cx);
                    window.remove_window();
                    AlertManager::activate_target(target.clone(), cx);
                })
                .icon(LucideIcon::Terminal),
            );
        }

        card
    }
}

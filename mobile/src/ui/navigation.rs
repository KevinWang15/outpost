//! Back buttons, Escape and edge gestures share the same dismissal rules.
use super::*;

impl Phone {
    pub(super) fn navigate_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.tool != Tool::None {
            return self.set_tool(Tool::None, w, cx);
        }
        match self.page {
            Page::Welcome if self.account.is_some() => self.cancel_add_account(w, cx),
            Page::Welcome | Page::Sessions => self.dismiss_keyboard(w, cx),
            Page::Chat => self.close_chat(w, cx),
            Page::History => self.history_back(w, cx),
            Page::Image => self.close_photo(cx),
            Page::Health => self.close_health(w, cx),
            Page::Profiles => self.close_profiles(w, cx),
            Page::Scope | Page::Alerts { .. } | Page::Accounts | Page::Preferences => {
                self.dismiss_keyboard(w, cx);
                self.page = self.panel_parent();
                cx.notify();
            }
            Page::Menu
            | Page::Split
            | Page::Switch
            | Page::Files
            | Page::Todo
            | Page::Confirm(_) => self.close_panel(w, cx),
            Page::New => self.cancel_creation(w, cx),
            Page::Terminal | Page::Preview => self.back(w, cx),
        }
    }

    // The back button and the page visible under the drag must agree.
    pub(super) fn panel_parent(&self) -> Page {
        match self.page {
            Page::Menu | Page::Split | Page::Switch | Page::Confirm(Confirm::Restart) => {
                Page::Terminal
            }
            Page::Confirm(Confirm::DiscardNotes) => Page::Todo,
            Page::Scope
            | Page::Accounts
            | Page::Alerts {
                from_accounts: false,
            } => Page::Sessions,
            Page::Preferences if self.selected.is_some() => Page::Menu,
            Page::Preferences | Page::Alerts { .. } | Page::Profiles | Page::Health => {
                Page::Accounts
            }
            Page::Files if self.files.has_preview() => Page::Files,
            Page::Todo | Page::Files | Page::Confirm(_) => Page::Menu,
            _ => self.page,
        }
    }

    pub(super) fn navigation(
        &self,
        content: Div,
        bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Separate stacks keep an outgoing page's spring from moving its parent.
        let (id, enabled) = match self.page {
            Page::Scope => ("scope", true),
            Page::Accounts => ("accounts", true),
            Page::Alerts { .. } => ("alerts", true),
            Page::Preferences => ("preferences", true),
            Page::Health => ("health", true),
            Page::Profiles => ("profiles", !self.editing_profile()),
            Page::Menu => ("menu", true),
            Page::Switch | Page::Split => ("switch", true),
            Page::Files => {
                let id = if self.files.has_preview() {
                    "file-preview"
                } else {
                    "file-list"
                };
                (id, self.files.can_swipe_back())
            }
            Page::Todo => ("todo", self.job.is_none()),
            // Keep terminal pans, unsaved forms and modal gestures with their owners.
            _ => return content.into_any_element(),
        };
        let parent = self.panel_parent();
        // Only lay out the previous page while a drag exposes it. An offscreen
        // session list would keep animating, and a hidden terminal would repaint.
        let phone = cx.entity();
        let previous = canvas(
            move |bounds, w, cx| {
                if !w.content_mask().bounds.intersects(&bounds) {
                    return None;
                }
                let mut layer = phone.update(cx, |s, cx| {
                    let page = if parent == Page::Files {
                        s.file_content(None, cx).pb(bottom)
                    } else {
                        s.page_view(parent, bounds.size, bottom, false, w, cx)
                    };
                    page.child(div().absolute().inset_0().bg(rgba(0x00000033)))
                        .into_any_element()
                });
                layer.prepaint_as_root(bounds.origin, bounds.size.into(), w, cx);
                Some(layer)
            },
            |_, layer, w, cx| {
                if let Some(mut layer) = layer {
                    layer.paint(w, cx);
                }
            },
        )
        .size_full();
        mobile::navigation_stack(id, 1, cx.listener(|s, _, w, cx| s.navigate_back(w, cx)))
            .gestures_enabled(enabled)
            .child(previous)
            .child(content)
            .into_any_element()
    }
}

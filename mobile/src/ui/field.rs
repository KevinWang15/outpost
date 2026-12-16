//! Fields share the GPUI model on every platform. On a phone the fixed
//! search/address fields are native even before the first tap. Scrollable
//! forms keep one editor at the focused row so the rest can scroll normally.
use super::{
    editor::{Model, Slot},
    *,
};
use gpui::components::{input, text_box};

pub(super) struct Field<T: 'static> {
    state: Entity<T>,
    hint: &'static str,
    kind: EditorKind,
    rows: usize,
}

impl<T> Field<T> {
    pub fn new(state: Entity<T>, hint: &'static str, kind: EditorKind, rows: usize) -> Self {
        Self {
            state,
            hint,
            kind,
            rows,
        }
    }
}

impl<T> Clone for Field<T> {
    fn clone(&self) -> Self {
        Self::new(self.state.clone(), self.hint, self.kind, self.rows)
    }
}

impl<T> std::ops::Deref for Field<T> {
    type Target = Entity<T>;
    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl Field<InputState> {
    pub fn search(hint: &'static str, cx: &mut Context<Phone>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(cx)
                .leading_icon(LucideIcon::Search)
                .clearable(true)
                .placeholder(hint)
                .size(ComponentSize::Lg)
        });
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        Self::new(input, hint, EditorKind::Search, 1)
    }

    pub fn view(&self, cx: &Context<Phone>) -> impl IntoElement {
        control(Model::Line(self.state.clone()), self.hint, self.kind, 1, cx)
    }
}

impl Field<TextBoxState> {
    pub fn view(&self, cx: &Context<Phone>) -> impl IntoElement {
        control(
            Model::Block(self.state.clone()),
            self.hint,
            self.kind,
            self.rows,
            cx,
        )
    }
}

pub(super) const ADDRESS_HINT: &str = "outpost.example.com";
pub(super) const SEARCH_HINT: &str = "Search sessions";
pub(super) const FIND_HINT: &str = "Find in terminal";

fn control(
    model: Model,
    hint: &'static str,
    kind: EditorKind,
    rows: usize,
    cx: &Context<Phone>,
) -> Control {
    Control {
        owner: cx.entity(),
        slot: Slot { model, hint, kind },
        rows,
    }
}

#[derive(IntoElement)]
struct Control {
    owner: Entity<Phone>,
    slot: Slot,
    rows: usize,
}

impl RenderOnce for Control {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        let phone = self.owner.read(cx);
        let Slot {
            ref model,
            kind,
            hint,
        } = self.slot;
        if phone.editor.native.is_none() {
            return match model {
                Model::Line(s) => input(s).w_full().into_any_element(),
                Model::Block(s) => text_box(s).w_full().into_any_element(),
            };
        }

        let focus = model.focus(cx);
        let focused = focus.is_focused(w);
        let height = match kind {
            EditorKind::Search | EditorKind::Find => ComponentSize::Lg.height(),
            EditorKind::Multiline => px(22. * self.rows as f32 + 24.),
            _ => ComponentSize::Xl.height(),
        };
        // A navigation gesture also paints part of the previous page.
        // Never let its field take the keyboard or cover the active page.
        let mount = match kind {
            EditorKind::Search => matches!(
                phone.page,
                Page::Sessions | Page::Switch | Page::Split | Page::New | Page::History
            ),
            EditorKind::Multiline if phone.page == Page::Chat => true,
            EditorKind::Find => {
                matches!(phone.page, Page::Terminal | Page::Preview) && phone.tool == Tool::Find
            }
            EditorKind::Address => phone.page == Page::Welcome,
            _ => focused && matches!(phone.page, Page::Profiles | Page::New | Page::Todo),
        };
        let id = match model {
            Model::Line(s) => s.entity_id(),
            Model::Block(s) => s.entity_id(),
        };
        let frame = div()
            .id(("native-field", id))
            .track_focus(&focus)
            .w_full()
            .h(height)
            .flex_shrink_0()
            .rounded(px(13.))
            .bg(rgb(SURFACE));
        if mount {
            return frame
                .child(self.slot.surface(self.owner).size_full())
                .into_any_element();
        }
        let value = model.value(cx);
        let text = if value.is_empty() {
            hint.to_owned()
        } else if kind == EditorKind::Secret {
            "••••••••".to_owned()
        } else {
            value.chars().take(1024).collect()
        };
        frame
            .aria_label(hint)
            .border_1()
            .border_color(rgb(STROKE))
            .px(px(14.))
            .flex()
            .overflow_hidden()
            .when(kind == EditorKind::Multiline, |d| d.pt(px(12.)))
            .when(kind != EditorKind::Multiline, |d| d.items_center())
            .text_size(px(16.))
            .line_height(px(22.))
            .text_color(rgb(if value.is_empty() { 0x929292 } else { TEXT }))
            .child(
                div()
                    .w_full()
                    .when(kind != EditorKind::Multiline, |d| d.truncate())
                    .child(text),
            )
            .on_click(move |_, w, cx| focus.focus(w, cx))
            .into_any_element()
    }
}

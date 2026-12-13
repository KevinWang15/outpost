//! Common phone navigation, grouped rows and keyboard-aware forms.
use super::*;

pub(super) fn section(title: impl Into<SharedString>) -> Div {
    div()
        .mt(px(18.))
        .mb(px(8.))
        .flex_shrink_0()
        .text_size(px(14.))
        .text_color(rgb(MUTED))
        .child(title.into())
}
pub(super) fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .mt(px(8.))
        .text_size(px(14.))
        .line_height(px(20.))
        .text_color(rgb(MUTED))
        .child(text.into())
}
pub(super) fn group() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .rounded(px(14.))
        .bg(rgb(0x191919))
        .overflow_hidden()
}
pub(super) fn row(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    title: impl Into<SharedString>,
) -> Stateful<Div> {
    row_with_icon(id, lucide_icon(icon).size(px(19.)).color(rgb(TEXT)), title)
}

pub(super) fn row_with_icon(
    id: impl Into<ElementId>,
    icon: impl IntoElement,
    title: impl Into<SharedString>,
) -> Stateful<Div> {
    let label = title.into();
    div()
        .id(id)
        .aria_label(label.clone())
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(14.))
        .h(px(52.))
        .flex_shrink_0()
        .active(|d| d.bg(rgb(BORDER)))
        .child(icon)
        .child(div().flex_1().min_w_0().truncate().child(label))
}
pub(super) fn chevron() -> impl IntoElement {
    lucide_icon(LucideIcon::ChevronRight)
        .size(px(17.))
        .color(rgb(MUTED))
}
pub(super) fn action(id: &'static str, label: &'static str, enabled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .aria_label(label)
        .h(px(50.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .bg(rgb(if enabled { WHITE } else { BORDER }))
        .text_color(rgb(if enabled { BLACK } else { MUTED }))
        .child(label)
}
pub(super) fn field(
    hint: &'static str,
    value: &str,
    limit: usize,
    cx: &mut Context<Phone>,
) -> Entity<InputState> {
    let field = cx.new(|cx| {
        InputState::new(cx)
            .size(ComponentSize::Xl)
            .placeholder(hint)
            .clearable(true)
            .max_length(limit)
    });
    field.update(cx, |state, cx| state.set_value_silent(value.to_owned(), cx));
    field
}
pub(super) fn multiline(
    hint: &'static str,
    value: &str,
    limit: usize,
    rows: usize,
    cx: &mut Context<Phone>,
) -> Entity<TextBoxState> {
    let editor = cx.new(|cx| {
        TextBoxState::new(cx)
            .size(ComponentSize::Lg)
            .rows(rows)
            .max_length(limit)
            .soft_wrap(true)
            .submit_on_enter(false)
            .placeholder(hint)
    });
    editor.update(cx, |state, cx| state.set_value_silent(value.to_owned(), cx));
    editor
}
pub(super) fn scroll(id: &'static str, body: impl IntoElement) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(div().flex().flex_col().px(px(18.)).pb(px(22.)).child(body))
}
impl Phone {
    pub(super) fn panel(
        &self,
        title: &'static str,
        back: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_size(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px(px(6.))
                    .h(px(60.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(self.button("panel-back", LucideIcon::ChevronLeft, "Back", back, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when(
                        matches!(
                            self.page,
                            Page::Todo | Page::New | Page::Switch | Page::Profiles
                        ),
                        |d| {
                            d.child(self.button(
                                "dismiss-input",
                                LucideIcon::KeyboardOff,
                                "Dismiss keyboard",
                                |s, w, cx| s.dismiss_keyboard(w, cx),
                                cx,
                            ))
                        },
                    ),
            )
            .when_some(self.notice.clone(), |s, msg| s.child(self.banner(msg, cx)))
    }
}

//! Common phone navigation, grouped rows and keyboard-aware forms.
use super::*;

pub(super) fn section(title: impl Into<SharedString>) -> Div {
    div()
        .mt(px(20.))
        .mb(px(8.))
        .flex_shrink_0()
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0xc4c4c4))
        .child(title.into())
}
pub(super) fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .mt(px(8.))
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(rgb(MUTED))
        .child(text.into())
}
pub(super) fn standalone_row(row: impl IntoElement) -> Div {
    div().mt(px(12.)).child(mobile::grouped_list().child(row))
}

/// The enclosing row owns the label, accessibility state and full tap target.
pub(super) fn toggle(enabled: bool) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .w(px(44.))
        .h(px(26.))
        .rounded_full()
        .px(px(3.))
        .bg(rgb(if enabled { WHITE } else { 0x434343 }))
        .when(enabled, |s| s.justify_end())
        .child(
            div()
                .size(px(20.))
                .rounded_full()
                .bg(rgb(if enabled { BLACK } else { WHITE })),
        )
}

pub(super) fn toggle_row(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    label: &'static str,
    enabled: bool,
) -> Stateful<Div> {
    row(id, icon, label)
        .role(Role::Switch)
        .aria_toggled(enabled.into())
        .child(toggle(enabled))
}

/// Touch-sized segment shared by the Sessions and History filters.
pub(super) fn segment(id: impl Into<ElementId>, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .justify_center()
        .h(px(44.))
        .rounded(px(10.))
        .text_color(rgb(if selected { WHITE } else { MUTED }))
        .when(selected, |d| {
            d.bg(rgb(STROKE)).font_weight(FontWeight::SEMIBOLD)
        })
        .active(|d| d.bg(rgb(BORDER)))
}

pub(super) fn count_badge(count: usize, highlighted: bool) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .min_w(px(21.))
        .h(px(21.))
        .px(px(6.))
        .rounded_full()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .bg(rgb(if highlighted { TEXT } else { 0x454545 }))
        .text_color(rgb(if highlighted { BLACK } else { TEXT }))
        .child(count.to_string())
}

pub(super) fn check(row: Stateful<Div>, selected: bool) -> Stateful<Div> {
    row.aria_selected(selected).when(selected, |d| {
        d.font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(WHITE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(21.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(TEXT))
                    .child(
                        lucide_icon(LucideIcon::Check)
                            .size(px(14.))
                            .color(rgb(BLACK)),
                    ),
            )
    })
}

pub(super) fn row(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    title: impl Into<SharedString>,
) -> Stateful<Div> {
    let title = title.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title.clone())
        .flex()
        .items_center()
        .pr(px(14.))
        .gap(px(6.))
        .active(|d| d.bg(rgb(BORDER)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(mobile::grouped_row(title).icon(icon)),
        )
}

pub(super) fn row_with_icon(
    id: impl Into<ElementId>,
    icon: impl IntoElement,
    title: impl Into<SharedString>,
) -> Stateful<Div> {
    let label = title.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(14.))
        .h(px(50.))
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

/// Keep the field and its native editor in place during a request.
pub(super) fn submit_icon(
    id: &'static str,
    label: &'static str,
    icon: LucideIcon,
    ready: bool,
    busy: bool,
) -> Stateful<Div> {
    let active = ready && !busy;
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .size(px(44.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(if active { WHITE } else { BORDER }))
        .when(active, |s| s.active(|d| d.bg(rgb(0xc4c4c4))))
        .child(
            lucide_icon(if busy { LucideIcon::LoaderCircle } else { icon })
                .size(px(20.))
                .color(rgb(if active { BLACK } else { MUTED }))
                .when(busy, |i| i.spin()),
        )
}

pub(super) fn action(id: &'static str, label: &'static str, enabled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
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
        .when(enabled, |d| d.active(|d| d.bg(rgb(0xc4c4c4))))
        .child(label)
}
pub(super) fn field(
    hint: &'static str,
    value: &str,
    limit: usize,
    cx: &mut Context<Phone>,
) -> Field<InputState> {
    let field = cx.new(|cx| {
        InputState::new(cx)
            .size(ComponentSize::Xl)
            .placeholder(hint)
            .clearable(true)
            .max_length(limit)
    });
    field.update(cx, |state, cx| state.set_value_silent(value.to_owned(), cx));
    Field::new(field, hint, EditorKind::Text, 1)
}
pub(super) fn multiline(
    hint: &'static str,
    value: &str,
    limit: usize,
    rows: usize,
    cx: &mut Context<Phone>,
) -> Field<TextBoxState> {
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
    Field::new(editor, hint, EditorKind::Multiline, rows)
}
pub(super) fn scroll(id: impl Into<ElementId>, body: impl IntoElement) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(div().flex().flex_col().px(px(18.)).pb(px(22.)).child(body))
}
impl Phone {
    pub(super) fn panel(&self, title: impl Into<SharedString>, cx: &mut Context<Self>) -> Div {
        self.input_panel(title, false, cx)
    }

    pub(super) fn input_panel(
        &self,
        title: impl Into<SharedString>,
        keyboard_visible: bool,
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
                    .child(self.button(
                        "panel-back",
                        LucideIcon::ChevronLeft,
                        "Back",
                        Self::navigate_back,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.into()),
                    )
                    .when(keyboard_visible, |d| {
                        d.child(self.button(
                            "dismiss-input",
                            LucideIcon::KeyboardOff,
                            "Dismiss keyboard",
                            |s, w, cx| s.dismiss_keyboard(w, cx),
                            cx,
                        ))
                    }),
            )
            .when_some(self.notice.clone(), |s, msg| s.child(self.banner(msg, cx)))
    }
}

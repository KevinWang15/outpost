//! The same visible fields drive focus traversal and scrolling. A conditional
//! field disappears from both as soon as its row is removed.
use super::*;
use gpui::components::{input, text_box};

pub(super) struct Fields {
    body: mobile::KeyboardAvoidingView,
    bar: mobile::KeyboardAccessory,
    overlay: Option<AnyElement>,
}

impl FluentBuilder for Fields {}

impl Fields {
    pub fn new(id: &'static str) -> Self {
        Self {
            body: mobile::keyboard_avoiding_view(id),
            bar: mobile::keyboard_accessory("field-navigation"),
            overlay: None,
        }
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.body = self.body.child(child);
        self
    }

    pub fn field(mut self, focus: FocusHandle, row: impl IntoElement) -> Self {
        self.body = self.body.field(&focus, row);
        self.bar = self.bar.field(&focus);
        self
    }

    pub fn input(self, name: &'static str, field: &Entity<InputState>, cx: &App) -> Self {
        self.field(
            field.read(cx).focus_handle(cx),
            labeled(name, input(field).w_full()),
        )
    }

    pub fn multiline(self, name: &'static str, field: &Entity<TextBoxState>, cx: &App) -> Self {
        self.field(
            field.read(cx).focus_handle(cx),
            labeled(name, text_box(field).w_full()),
        )
    }

    pub fn overlay(mut self, element: impl IntoElement) -> Self {
        self.overlay = Some(element.into_any_element());
        self
    }

    pub fn finish(self, keyboard: bool, submit: Stateful<Div>, cx: &mut Context<Phone>) -> Div {
        let footer = if keyboard {
            self.bar
                .on_done(cx.listener(|s, _, w, cx| s.focus.focus(w, cx)))
                .into_any_element()
        } else {
            submit.mx(px(18.)).my(px(12.)).into_any_element()
        };
        div().flex_1().min_h_0().child(
            mobile::mobile_scaffold("editor")
                .child(
                    div()
                        .size_full()
                        .px(px(18.))
                        .child(self.body.child(div().h(px(12.)))),
                )
                .children(self.overlay)
                .bottom_bar(footer),
        )
    }
}

fn labeled(label: &'static str, field: impl IntoElement) -> Div {
    div().child(controls::section(label)).child(field)
}

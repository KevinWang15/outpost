//! The settings picker needs the same native search field as Sessions.
//! Selection follows the server's ID even when results share a name.
use super::*;
use gpui::components::InputEvent;

pub(super) struct Choices {
    picker: Picker,
    filter: Field<InputState>,
    scroll: UniformListScrollHandle,
}

struct Choice {
    id: Option<String>,
    name: String,
    selected: bool,
}

impl Picker {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Machine => "Machine",
            Self::Provider => "Provider",
            Self::Proxy => "Proxy",
        }
    }

    fn icon(self) -> LucideIcon {
        match self {
            Self::Proxy => LucideIcon::Network,
            _ => LucideIcon::Server,
        }
    }

    pub(super) fn row(self, name: &str, cx: &mut Context<Phone>) -> Stateful<Div> {
        row(self.title(), self.icon(), name.to_owned())
            .child(chevron())
            .on_click(cx.listener(move |s, _, w, cx| {
                s.dismiss_keyboard(w, cx);
                if let Some(f) = &mut s.creation {
                    let options = self.options(f, &s.catalogue.targets);
                    f.picker = Some(Choices::new(self, &options, cx));
                    cx.notify();
                }
            }))
    }

    fn options(self, form: &Form, targets: &[Target]) -> Vec<Choice> {
        if self == Self::Machine {
            return targets
                .iter()
                .map(|target| Choice {
                    selected: target.id == form.machine.id,
                    id: Some(target.id.clone()),
                    name: target.name.clone(),
                })
                .collect();
        }
        let (current, profiles) = form.profiles(self);
        let mut options = vec![Choice {
            id: None,
            name: "None".into(),
            selected: current.is_none(),
        }];
        options.extend(profiles.into_iter().map(|(id, name)| Choice {
            selected: current.as_ref() == Some(id),
            id: Some(id.clone()),
            name: name.clone(),
        }));
        options
    }

    fn choose(self, phone: &mut Phone, choice: &Choice, w: &mut Window, cx: &mut Context<Phone>) {
        phone.close_picker(w, cx);
        if choice.selected {
            return;
        }
        let Some(form) = &mut phone.creation else {
            return;
        };
        w.haptic_feedback(HapticFeedback::Selection);
        match self {
            Self::Machine => {
                if let Some(target) = phone
                    .catalogue
                    .targets
                    .iter()
                    .find(|t| Some(&t.id) == choice.id.as_ref())
                {
                    phone.choose_machine(target.clone(), cx);
                }
            }
            Self::Provider => form.launch.provider = choice.id.clone(),
            Self::Proxy => form.launch.proxy = choice.id.clone(),
        }
    }
}

impl Choices {
    fn new(picker: Picker, options: &[Choice], cx: &mut Context<Phone>) -> Self {
        let filter = Field::search("Search", cx);
        let scroll = UniformListScrollHandle::new();
        if let Some(index) = options.iter().position(|option| option.selected) {
            scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
        let results = scroll.clone();
        cx.subscribe(&filter, move |_, _, event, _| {
            if matches!(event, InputEvent::CommittedChange(_)) {
                results.scroll_to_item(0, ScrollStrategy::Top);
            }
        })
        .detach();
        Self {
            picker,
            filter,
            scroll,
        }
    }

    pub(super) fn view(&self, phone: &Phone, form: &Form, cx: &mut Context<Phone>) -> Div {
        let picker = self.picker;
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let mut rows = picker.options(form, &phone.catalogue.targets);
        rows.retain(|row| query.is_empty() || row.name.to_lowercase().contains(&query));
        let panel = phone.panel(picker.title(), cx).child(
            div()
                .mx(px(18.))
                .my(px(10.))
                .flex_shrink_0()
                .child(self.filter.view(cx)),
        );
        if rows.is_empty() {
            return panel.child(div().mx(px(18.)).child(hint("No matches")));
        }
        let owner = cx.entity();
        let rows = std::rc::Rc::new(rows);
        panel.child(
            uniform_list("choices", rows.len(), move |range, _, _| {
                range
                    .map(|i| {
                        let owner = owner.clone();
                        let rows = rows.clone();
                        let item = row(("choice", i), picker.icon(), rows[i].name.clone());
                        check(item, rows[i].selected)
                            .h(px(50.))
                            .on_click(move |_, w, cx| {
                                owner.update(cx, |s, cx| picker.choose(s, &rows[i], w, cx));
                            })
                    })
                    .collect()
            })
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .w_full(),
        )
    }
}

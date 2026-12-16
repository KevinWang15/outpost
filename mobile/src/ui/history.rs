//! Search stays on the selected server. The phone only keeps the pages being read.
use super::{controls::*, *};
use gpui::components::InputEvent;
use outpost_client::{
    ServiceError,
    api::{Call, HistoryRead},
};
use outpost_protocol::history::*;
use serde_json::{Value, json};

enum ResultPage {
    Hits(HistorySearchPage),
    Context(HistoryContextPage),
    Message(HistoryMessagePage),
}
#[derive(Default)]
pub(super) struct History {
    input: Option<Field<InputState>>,
    mode: usize,
    role: usize,
    query: Value,
    offset: usize,
    hits: Option<HistorySearchPage>,
    hit: Option<usize>,
    context: Option<HistoryContextPage>,
    message: Option<(String, usize, HistoryMessagePage)>,
}
impl History {
    // Keep the user's input and options, but never reuse a cursor or cached
    // page scoped to a different machine.
    pub(super) fn clear_results(&mut self) {
        *self = Self {
            input: self.input.take(),
            mode: self.mode,
            role: self.role,
            ..Self::default()
        };
    }
}

const MODES: [(&str, &str); 4] = [
    ("Mixed", "mixed"),
    ("Keywords", "keyword"),
    ("Exact", "substring"),
    ("Meaning", "semantic"),
];
const ROLES: [(&str, Option<&str>); 4] = [
    ("All roles", None),
    ("User", Some("user")),
    ("Assistant", Some("assistant")),
    ("Tools", Some("tool")),
];

async fn read(
    account: Arc<Account>,
    op: HistoryRead,
    body: Value,
) -> outpost_client::error::Result<ResultPage> {
    let page = account
        .request(Call::history(op, body))
        .await?
        .unwrap_or_default();
    match op {
        HistoryRead::Search => serde_json::from_value(page).map(ResultPage::Hits),
        HistoryRead::Context => serde_json::from_value(page).map(ResultPage::Context),
        HistoryRead::Message => serde_json::from_value(page).map(ResultPage::Message),
    }
    .map_err(|_| ServiceError::new("Unexpected History Search response. Check the server version."))
}

fn excerpt(label: String, text: String) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(7.))
        .p(px(14.))
        .rounded(px(14.))
        .bg(rgb(SURFACE))
        .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(label))
        .child(
            div()
                .text_size(px(15.))
                .line_height(px(22.))
                .whitespace_normal()
                .child(text),
        )
}

impl Phone {
    pub(super) fn open_history(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.page = Page::History;
        self.notice = None;
        if self.history.input.is_none() {
            let query = Field::search("Search conversations", cx);
            cx.subscribe_in(&query, w, |s, _, event: &InputEvent, w, cx| {
                if s.page == Page::History && matches!(event, InputEvent::Submit(_)) {
                    s.submit_history(w, cx);
                }
            })
            .detach();
            self.history.input = Some(query);
        }
        cx.notify()
    }
    pub(super) fn history_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.job = None;
        self.notice = None;
        if self.history.message.take().is_none() {
            if self.history.context.take().is_some() {
                self.history.hit = None
            } else {
                self.page = Page::Sessions;
            }
        }
        cx.notify()
    }
    pub(super) fn submit_history(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.editor.marked {
            return;
        }
        self.dismiss_keyboard(w, cx);
        let h = &mut self.history;
        let Some(input) = h.input.as_ref() else {
            return;
        };
        let query = input.read(cx).value().trim();
        if query.is_empty() {
            return;
        }
        if query.chars().count() > 2048 {
            self.notice = Some("Use 2,048 characters or fewer for your search.".into());
            cx.notify();
            return;
        }
        let target = self
            .servers
            .scope
            .as_ref()
            .and_then(|s| s.target.as_ref().map(|m| m.id.as_str()));
        h.query = json!({
            "query": query,
            "role": ROLES[h.role].1,
            "mode": MODES[h.mode].1,
            "machine": target,
            "groupBy": "message",
            "limit": 10
        });
        h.hits = None;
        self.read_history(HistoryRead::Search, json!({"offset":0}), cx)
    }
    fn read_history(&mut self, op: HistoryRead, mut body: Value, cx: &mut Context<Self>) {
        let Some(a) = self.account.clone() else {
            return;
        };
        let offset = body["offset"].as_u64().unwrap_or(0) as usize;
        let cursor = body["cursor"].as_str().unwrap_or_default().to_owned();
        if matches!(op, HistoryRead::Search) {
            body = self.history.query.clone();
            body["offset"] = offset.into();
        }
        self.run(
            read(a, op, body),
            move |s, page, _| {
                let h = &mut s.history;
                match page {
                    ResultPage::Hits(p) => {
                        h.hits = Some(p);
                        h.offset = offset;
                        h.hit = None;
                        h.context = None;
                    }
                    ResultPage::Context(p) => h.context = Some(p),
                    ResultPage::Message(p) => h.message = Some((cursor, offset, p)),
                }
            },
            cx,
        )
    }
    fn history_action(
        &self,
        id: impl Into<ElementId>,
        title: &str,
        op: HistoryRead,
        body: Value,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        row(id, LucideIcon::ChevronRight, title.to_owned()).when(self.job.is_none(), |d| {
            d.on_click(cx.listener(move |s, _, _, cx| s.read_history(op, body.clone(), cx)))
        })
    }
    pub(super) fn history_view(&self, cx: &mut Context<Self>) -> Div {
        use HistoryRead::*;
        let h = &self.history;
        let mut panel = self.panel("History Search", cx);
        let mut body = div().flex().flex_col().gap(px(12.));
        if self.job.is_some() {
            panel = panel.child(div().text_center().child(hint("Searching…")))
        }
        if let Some((cursor, offset, page)) = &h.message {
            if *offset > 0 {
                body = body.child(self.history_action(
                    "prev-text",
                    "Previous part",
                    Message,
                    json!({"cursor":cursor,"offset":offset.saturating_sub(3000),"limit":3000}),
                    cx,
                ))
            }
            let text = page.text.clone();
            body = body
                .child(excerpt(
                    format!(
                        "{} of {} characters",
                        offset + text.chars().count(),
                        page.total_chars
                    ),
                    text.clone(),
                ))
                .child(
                    row("copy-page", LucideIcon::Copy, "Copy this part").on_click(cx.listener(
                        move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                        },
                    )),
                );
            if let Some(next) = page.next_offset {
                body = body.child(self.history_action(
                    "next-text",
                    "Next part",
                    Message,
                    json!({"cursor":cursor,"offset":next,"limit":3000}),
                    cx,
                ))
            }
            return panel.child(scroll("history-message", body));
        }
        if let Some(context) = &h.context {
            let hit = h.hit.and_then(|i| h.hits.as_ref()?.results.get(i));
            if let Some(hit) = hit {
                body = body
                    .child(section(hit.title.clone()))
                    .child(hint(format!("{} · {}", hit.machine.name, hit.cwd)));
                if let Some(choice) = self
                    .catalogue
                    .sessions
                    .iter()
                    .find(|s| {
                        Some(&s.session.session_id) == hit.outpost_session_id.as_ref()
                            && s.session.target_id == hit.machine.id
                            && self
                                .account
                                .as_ref()
                                .is_some_and(|a| a.owns_session(&s.session))
                    })
                    .cloned()
                {
                    body = body.child(
                        row("go-session", LucideIcon::Terminal, "Open terminal").on_click(
                            cx.listener(move |s, _, w, cx| s.open(choice.clone(), w, cx)),
                        ),
                    );
                }
            }
            if let Some(cursor) = &context.before_cursor {
                body = body.child(self.history_action(
                    "earlier",
                    "Earlier messages",
                    Context,
                    json!({"cursor":cursor,"direction":"before"}),
                    cx,
                ))
            }
            for (i, msg) in context.messages.iter().enumerate() {
                let e = &msg.excerpt;
                let found = hit.filter(|v| v.excerpt.cursor == e.cursor);
                let snippet = found.filter(|v| msg.truncated && v.snippet_offset > 0);
                let label = format!(
                    "{:?}  ·  {}",
                    e.role,
                    e.timestamp.as_deref().unwrap_or_default()
                );
                body = body.child(
                    excerpt(label, snippet.map_or(&e.text, |v| &v.excerpt.text).clone())
                        .when(found.is_some(), |d| d.border_1().border_color(rgb(MUTED))),
                );
                if e.source_truncated {
                    body = body.child(hint("The saved copy of this message is incomplete."));
                }
                if msg.truncated {
                    let offset = snippet.map_or(0, |v| v.snippet_offset);
                    body = body.child(self.history_action(
                        ("read", i),
                        "Read message",
                        Message,
                        json!({"cursor": e.cursor, "offset": offset, "limit": 3000}),
                        cx,
                    ));
                }
            }
            if let Some(cursor) = &context.after_cursor {
                body = body.child(self.history_action(
                    "later",
                    "Later messages",
                    Context,
                    json!({"cursor":cursor,"direction":"after"}),
                    cx,
                ))
            }
            return panel.child(scroll("history-context", body));
        }
        let Some(query) = &h.input else { return panel };
        let server = self.account.as_ref().map(|a| a.name()).unwrap_or_default();
        let scope = self
            .servers
            .scope
            .as_ref()
            .and_then(|v| v.target.as_ref())
            .map_or("All machines", |t| &t.name);
        panel = panel
            .child(div().px(px(16.)).child(hint(format!("{server} · {scope}"))))
            .child(
                div()
                    .flex()
                    .items_center()
                    .px(px(14.))
                    .pt(px(12.))
                    .child(div().flex_1().min_w_0().child(query.view(cx)))
                    .child(self.button(
                        "run-search",
                        LucideIcon::Search,
                        "Search history",
                        Self::submit_history,
                        cx,
                    )),
            );
        let options =
            |role: bool, labels: [&str; 4], selected: usize, cx: &mut gpui::Context<Self>| {
                div().flex().gap(px(4.)).px(px(14.)).pt(px(7.)).children(
                    labels.into_iter().enumerate().map(|(i, label)| {
                        div()
                            .id(("history-option", i + usize::from(role) * 4))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_center()
                            .rounded(px(10.))
                            .py(px(9.))
                            .text_size(px(12.))
                            .bg(rgb(if selected == i { STROKE } else { PANEL }))
                            .text_color(rgb(if selected == i { WHITE } else { MUTED }))
                            .child(label.to_owned())
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if role {
                                    s.history.role = i
                                } else {
                                    s.history.mode = i
                                }
                                s.submit_history(w, cx);
                                cx.notify()
                            }))
                    }),
                )
            };
        panel = panel
            .child(options(false, MODES.map(|v| v.0), h.mode, cx))
            .child(options(true, ROLES.map(|v| v.0), h.role, cx));
        if let Some(hits) = &h.hits {
            if matches!(hits.semantic_status.as_str(), "unavailable" | "pending") {
                body = body.child(hint(
                    "Text results only. Semantic search is unavailable on this server.",
                ));
            }
            if hits.partial {
                body = body.child(hint("Some results are unavailable."))
            }
            if h.offset > 0 {
                body = body.child(self.history_action(
                    "prev-hits",
                    "Previous results",
                    Search,
                    json!({"offset":h.offset.saturating_sub(10)}),
                    cx,
                ));
            }
            if hits.results.is_empty() {
                body = body.child(hint("No matching messages."))
            }
            for (i, hit) in hits.results.iter().enumerate() {
                let cursor = hit.excerpt.cursor.clone();
                let label = format!(
                    "{}  ·  {}  ·  {:?}",
                    hit.title, hit.machine.name, hit.excerpt.role
                );
                body = body.child(
                    excerpt(label, hit.excerpt.text.chars().take(380).collect())
                        .id(("hit", i))
                        .active(|d| d.bg(rgb(STROKE)))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.dismiss_keyboard(w, cx);
                            s.history.hit = Some(i);
                            s.read_history(
                                Context,
                                json!({"cursor":cursor,"direction":"around"}),
                                cx,
                            )
                        })),
                );
            }
            if let Some(offset) = hits.next_offset {
                body = body.child(self.history_action(
                    "more-hits",
                    "Next results",
                    Search,
                    json!({"offset":offset}),
                    cx,
                ))
            }
        } else if self.job.is_none() {
            body = body.child(hint(
                "Search messages and tool output. Open a result to read the surrounding conversation.",
            ));
        }
        panel.child(scroll("history-results", body.pt(px(12.))))
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::HistorySearchPage;
    use crate::ui::{demo, servers::Scope};
    use gpui::TestAppContext;

    #[test]
    fn changing_machines_keeps_search_text_and_discards_old_pages() {
        outpost_client::api::install_tls();
        let mut app = TestAppContext::single();
        app.update(crate::ui::init);
        app.add_window(demo::catalogue)
            .update(&mut app, |s, w, cx| {
                s.open_history(w, cx);
                let input = s.history.input.clone().unwrap();
                input.update(cx, |edit, cx| edit.set_value_silent("构建".to_owned(), cx));
                s.history.hits = Some(HistorySearchPage {
                    results: vec![],
                    next_offset: Some(10),
                    partial: false,
                    semantic_status: "used".into(),
                });
                s.history_back(w, cx);
                s.set_scope(Some(Scope {
                    account: s.account.clone().unwrap(),
                    target: Some(s.catalogue.targets[1].clone()),
                }));
                s.open_history(w, cx);
                assert!(s.history.hits.is_none());
                assert_eq!(s.history.input.as_ref().unwrap().read(cx).value(), "构建");
            })
            .unwrap();
    }
}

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
    results_scroll: ScrollHandle,
    hit: Option<usize>,
    context: Option<HistoryContextPage>,
    context_scroll: ScrollHandle,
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

    fn selected_hit(&self) -> Option<&HistorySearchHit> {
        self.hits.as_ref()?.results.get(self.hit?)
    }

    fn show_context(&mut self, page: HistoryContextPage, earlier: bool) {
        self.context_scroll = ScrollHandle::new();
        if earlier {
            self.context_scroll.scroll_to_bottom();
        } else if let Some(hit) = self.selected_hit()
            && let Some(i) = page
                .messages
                .iter()
                .position(|m| m.excerpt.cursor == hit.excerpt.cursor)
        {
            // The first child holds the session details and paging action.
            self.context_scroll.scroll_to_top_of_item(i + 1);
        }
        self.context = Some(page);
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

fn excerpt(label: String, text: &str, query: &str) -> Div {
    let mut content = StyledText::new(text.to_owned());
    if !query.is_empty() {
        // ASCII folding preserves UTF-8 offsets, including mixed Chinese and English text.
        let style = HighlightStyle {
            color: Some(rgb(WHITE).into()),
            background_color: Some(rgb(0x515151).into()),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        content = content.with_highlights(
            text.to_ascii_lowercase()
                .match_indices(&query.to_ascii_lowercase())
                .map(|(at, term)| (at..at + term.len(), style)),
        );
    }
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
                .child(content),
        )
}

impl Phone {
    pub(super) fn open_history(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.page = Page::History;
        self.notice = None;
        if self.history.input.is_none() {
            let query = Field::search("Search conversations", cx);
            cx.subscribe_in(&query, w, |s, field, event: &InputEvent, w, cx| {
                if s.page != Page::History {
                    return;
                }
                match event {
                    InputEvent::Submit(_) => s.submit_history(w, cx),
                    // Native edit and submit can arrive in the same frame.
                    InputEvent::CommittedChange(_)
                        if s.history.query["query"]
                            .as_str()
                            .is_some_and(|term| term != field.read(cx).value().trim()) =>
                    {
                        s.job = None;
                        s.notice = None;
                        s.history.clear_results();
                        cx.notify();
                    }
                    _ => {}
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
        let request = json!({
            "query": query,
            "role": ROLES[h.role].1,
            "mode": MODES[h.mode].1,
            "machine": target,
            "groupBy": "message",
            "limit": 10
        });
        if self.job.is_some() && request == h.query {
            return;
        }
        h.query = request;
        h.hits = None;
        self.read_history(HistoryRead::Search, json!({"offset":0}), cx)
    }
    fn read_history(&mut self, op: HistoryRead, mut body: Value, cx: &mut Context<Self>) {
        let Some(a) = self.account.clone() else {
            return;
        };
        let offset = body["offset"].as_u64().unwrap_or(0) as usize;
        let cursor = body["cursor"].as_str().unwrap_or_default().to_owned();
        let earlier = body["direction"] == "before";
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
                        h.results_scroll = ScrollHandle::new();
                        h.offset = offset;
                        h.hit = None;
                        h.context = None;
                    }
                    ResultPage::Context(p) => h.show_context(p, earlier),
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
    pub(super) fn history_view(
        &self,
        height: Pixels,
        keyboard_visible: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        use HistoryRead::*;
        let h = &self.history;
        let term = h.query["query"].as_str().unwrap_or_default();
        let mut panel = self.input_panel(
            if h.message.is_some() {
                "Message".to_owned()
            } else if h.context.is_some() {
                h.selected_hit()
                    .map_or_else(|| "Conversation".into(), |hit| hit.title.clone())
            } else {
                "History Search".to_owned()
            },
            keyboard_visible,
            cx,
        );
        let mut body = div().flex().flex_col().gap(px(12.));
        if self.job.is_some() && h.hits.is_some() {
            panel = panel.child(div().text_center().child(hint("Loading…")))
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
                        "{}–{} of {} characters",
                        offset + 1,
                        offset + text.chars().count(),
                        page.total_chars
                    ),
                    &text,
                    term,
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
            return panel.child(scroll(("history-message", *offset), body));
        }
        if let Some(context) = &h.context {
            let hit = h.selected_hit();
            if let Some(hit) = hit {
                body = body.child(hint(format!("{} · {}", hit.machine.name, hit.cwd)));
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
            // Keep one direct child per message so a long earlier reply can't
            // push the match off screen. Back restores this same reading position.
            let mut thread = div()
                .id("history-context")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&h.context_scroll)
                .px(px(18.))
                .pb(px(22.))
                .child(body);
            for (i, msg) in context.messages.iter().enumerate() {
                let e = &msg.excerpt;
                let found = hit.filter(|v| v.excerpt.cursor == e.cursor);
                let snippet = found.filter(|v| msg.truncated && v.snippet_offset > 0);
                let mut label = format!("{:?}", e.role);
                if found.is_some() {
                    label.push_str("  ·  Match");
                }
                if let Some(time) = &e.timestamp {
                    label.push_str(&format!("  ·  {time}"));
                }
                let mut message = div().pt(px(12.)).child(
                    excerpt(label, snippet.map_or(&e.text, |v| &v.excerpt.text), term)
                        .when(found.is_some(), |d| d.border_1().border_color(rgb(MUTED))),
                );
                if e.source_truncated {
                    message = message.child(hint("The saved copy of this message is incomplete."));
                }
                if msg.truncated {
                    let offset = snippet.map_or(0, |v| v.snippet_offset);
                    message = message.child(self.history_action(
                        ("read", i),
                        "Read message",
                        Message,
                        json!({"cursor": e.cursor, "offset": offset, "limit": 3000}),
                        cx,
                    ));
                }
                thread = thread.child(message);
            }
            if let Some(cursor) = &context.after_cursor {
                thread = thread.child(self.history_action(
                    "later",
                    "Later messages",
                    Context,
                    json!({"cursor":cursor,"direction":"after"}),
                    cx,
                ))
            }
            return panel.child(thread);
        }
        self.history_results(panel, height, cx)
    }

    fn history_results(&self, mut panel: Div, height: Pixels, cx: &mut Context<Self>) -> Div {
        use HistoryRead::*;
        let h = &self.history;
        let mut body = div().flex().flex_col().gap(px(12.));
        let Some(query) = &h.input else { return panel };
        let server = self.account.as_ref().map(|a| a.name()).unwrap_or_default();
        let scope = self
            .servers
            .scope
            .as_ref()
            .and_then(|v| v.target.as_ref())
            .map_or("All machines", |t| &t.name);
        let ready = !query.read(cx).value().trim().is_empty();
        let searching = self.job.is_some() && h.hits.is_none();
        panel = panel
            .when(height >= px(220.), |d| {
                d.child(
                    div()
                        .mx(px(18.))
                        .mt(px(8.))
                        .truncate()
                        .text_size(px(13.))
                        .text_color(rgb(MUTED))
                        .child(format!("{server} · {scope}")),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .mx(px(18.))
                    .gap(px(8.))
                    .my(px(10.))
                    .child(div().flex_1().min_w_0().child(query.view(cx)))
                    .child(
                        submit_icon(
                            "run-search",
                            "Search history",
                            LucideIcon::ArrowRight,
                            ready,
                            searching,
                        )
                        .on_click(cx.listener(|s, _, w, cx| s.submit_history(w, cx))),
                    ),
            );
        if height >= px(260.) {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(self.history_options(false, MODES.map(|v| v.0), h.mode, cx))
                    .child(self.history_options(true, ROLES.map(|v| v.0), h.role, cx)),
            );
        }
        if let Some(hits) = &h.hits {
            let term = h.query["query"].as_str().unwrap_or_default();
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
                    excerpt(label.clone(), &hit.excerpt.text, term)
                        .id(("hit", i))
                        .role(Role::Button)
                        .aria_label(format!("Open conversation, {label}"))
                        .aria_description(hit.excerpt.text.clone())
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
        } else if searching {
            body = body.child(div().text_center().child(hint("Searching…")));
        } else if height >= px(360.) && self.notice.is_none() {
            body = body.child(hint(
                "Search messages and tool output. Open a match to read the conversation.",
            ));
        }
        panel.child(scroll("history-results", body).track_scroll(&h.results_scroll))
    }

    fn history_options(
        &self,
        role: bool,
        labels: [&'static str; 4],
        selected: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let name = if role { "Message role" } else { "Search mode" };
        div()
            .id(name)
            .role(Role::RadioGroup)
            .aria_label(name)
            .flex()
            .rounded(px(13.))
            .bg(rgb(SURFACE))
            .p(px(3.))
            .children(labels.into_iter().enumerate().map(|(i, label)| {
                segment(("history-option", i), i == selected)
                    .role(Role::RadioButton)
                    .aria_label(label)
                    .aria_toggled((i == selected).into())
                    .text_size(px(13.))
                    .child(div().truncate().child(label))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if s.editor.marked || i == selected {
                            return;
                        }
                        w.haptic_feedback(HapticFeedback::Selection);
                        if role {
                            s.history.role = i
                        } else {
                            s.history.mode = i
                        }
                        s.submit_history(w, cx);
                        cx.notify();
                    }))
            }))
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::HistorySearchPage;
    use crate::ui::{demo, servers::Scope};
    use gpui::TestAppContext;

    #[test]
    fn edits_clear_stale_history_but_keep_a_search_submitted_in_the_same_frame() {
        outpost_client::api::install_tls();
        let mut app = TestAppContext::single();
        app.update(crate::ui::init);
        let window = app.add_window(demo::catalogue);
        window
            .update(&mut app, |s, w, cx| {
                s.open_history(w, cx);
                s.history
                    .input
                    .as_ref()
                    .unwrap()
                    .update(cx, |edit, cx| edit.set_value("构建", cx));
                s.history.query = serde_json::json!({"query":"构建"});
                s.history.hits = Some(HistorySearchPage {
                    results: vec![],
                    next_offset: None,
                    partial: false,
                    semantic_status: "used".into(),
                });
            })
            .unwrap();
        window
            .update(&mut app, |s, _, cx| {
                assert!(s.history.hits.is_some());
                s.history
                    .input
                    .as_ref()
                    .unwrap()
                    .update(cx, |edit, cx| edit.set_value("构建 UI", cx));
            })
            .unwrap();
        window
            .update(&mut app, |s, _, cx| {
                assert!(s.history.hits.is_none());
                assert_eq!(
                    s.history.input.as_ref().unwrap().read(cx).value(),
                    "构建 UI"
                );
            })
            .unwrap();
    }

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

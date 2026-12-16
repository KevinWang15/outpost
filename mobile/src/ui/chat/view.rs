//! GPUI rendering for the selected server's Chat connection.
use super::{transcript::transcript, *};
use crate::ui::controls::*;

impl Phone {
    pub(in crate::ui) fn chat_view(&self, keyboard_visible: bool, cx: &mut Context<Self>) -> Div {
        let chat = &self.chat;
        let active = chat.active.as_ref();
        let panel = self.input_panel(
            active.map_or("Chat", |c| &c.title).to_owned(),
            keyboard_visible,
            cx,
        );
        if !chat.connected {
            return panel.child(if chat.socket.is_some() || self.job.is_some() {
                div().text_center().child(hint("Connecting…"))
            } else {
                div().p(px(18.)).child(
                    action("retry-chat", "Reconnect", true)
                        .on_click(cx.listener(|s, _, _, cx| s.connect_chat(cx))),
                )
            });
        }
        let Some(c) = active else {
            let mut body = div().child(hint(
                self.account
                    .as_ref()
                    .map(|a| a.subtitle())
                    .unwrap_or_default(),
            ));
            if !chat.channels.is_empty() {
                body = body.child(section("Channels"));
            }
            for (i, item) in chat.channels.iter().enumerate() {
                let title = format!("# {}", item.channel.name);
                let thread = Thread::Channel(item.channel.id.clone());
                body = body.child(
                    row(("channel", i), LucideIcon::MessagesSquare, title.clone())
                        .child(chevron())
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.choose_chat(thread.clone(), title.clone(), cx)
                        })),
                );
            }
            body = body.child(section("Sessions"));
            if chat.sessions.is_empty() {
                body = body.child(hint("No sessions available on this server."))
            }
            for (i, item) in chat.sessions.iter().enumerate() {
                let title = item.session.name.clone();
                let detail = format!("{} · {}", item.target, item.session.tool.label());
                let thread = Thread::Direct(item.target_id.clone(), item.session.id.clone());
                body = body.child(
                    div()
                        .id(("chat", i))
                        .role(Role::Button)
                        .aria_label(format!("{title}, {detail}"))
                        .py(px(7.))
                        .rounded(px(12.))
                        .active(|d| d.bg(rgb(SURFACE)))
                        .child(
                            mobile::grouped_row(title.clone())
                                .icon(LucideIcon::MessageSquare)
                                .description(detail)
                                .accessory(chevron()),
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.choose_chat(thread.clone(), title.clone(), cx)
                        })),
                );
            }
            return panel.child(scroll("conversations", body));
        };
        let mut body = div().flex().flex_col().gap(px(10.)).p(px(14.));
        let pending = chat.pending.get(&c.thread);
        let sending = pending.is_some_and(|p| p.waiting);
        let mut composer = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .border_t_1()
            .border_color(rgb(BORDER))
            .p(px(10.))
            .child(div().flex_1().min_w_0().child(c.draft.view(cx)))
            .child(
                submit_icon(
                    "send-chat",
                    if sending { "Sending" } else { "Send" },
                    LucideIcon::ArrowUp,
                    !c.draft.read(cx).value().trim().is_empty(),
                    sending,
                )
                .on_click(cx.listener(|s, _, w, cx| s.send_chat(w, cx))),
            );
        match &c.thread {
            Thread::Channel(_) => {
                if c.more
                    && c.loading.is_none()
                    && let Some(first) = c.messages.first()
                {
                    let before = first.id.clone();
                    body = body.child(
                        row("older", LucideIcon::ChevronUp, "Older messages").on_click(
                            cx.listener(move |s, _, _, _| {
                                s.subscribe_chat(false, Some(before.clone()))
                            }),
                        ),
                    );
                }
                for m in &c.messages {
                    let author = match &m.author {
                        MessageAuthor::User => "You",
                        MessageAuthor::Outpost { .. } => "Outpost",
                        MessageAuthor::Session { name, .. } => name,
                    };
                    let text = if m.files.is_empty() {
                        m.text.clone()
                    } else {
                        format!(
                            "{}\n{}",
                            m.text,
                            m.files
                                .iter()
                                .map(|f| f.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    body = body.child(bubble(author, text));
                }
            }
            Thread::Direct(target, session) => {
                let (items, permissions) = transcript(&c.journal, c.limit);
                if items.is_empty() && c.link == LinkState::Live {
                    body = body.child(hint("Write a message to begin."));
                }
                if items.len() > c.limit {
                    body = body.child(
                        row("earlier-chat", LucideIcon::ChevronUp, "Earlier messages").on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(c) = &mut s.chat.active {
                                    c.limit += 50;
                                }
                                cx.notify();
                            }),
                        ),
                    );
                }
                let start = items.len().saturating_sub(c.limit);
                body = body.children(
                    items
                        .into_iter()
                        .skip(start)
                        .map(|(label, text)| bubble(&label, text)),
                );
                if c.link == LinkState::Live {
                    for (i, approval) in permissions.into_iter().enumerate() {
                        body =
                            body.child(section(format!("Approval requested · {}", approval.title)));
                        if let Some(detail) = approval.detail {
                            body = body.child(
                                div()
                                    .bg(rgb(SURFACE))
                                    .rounded(px(12.))
                                    .p(px(12.))
                                    .font_family(FAMILY)
                                    .text_size(px(14.))
                                    .line_height(px(20.))
                                    .whitespace_normal()
                                    .child(detail),
                            );
                        }
                        for (j, (option_id, name)) in approval.options.into_iter().enumerate() {
                            let (target_id, session_id, request) =
                                (target.clone(), session.clone(), approval.request.clone());
                            body = body.child(
                                row(
                                    SharedString::from(format!("decision-{i}-{j}")),
                                    LucideIcon::ChevronRight,
                                    name,
                                )
                                .on_click(cx.listener(
                                    move |s, _, _, cx| {
                                        s.command(Command::Permission {
                                            id: key(),
                                            target_id: target_id.clone(),
                                            session_id: session_id.clone(),
                                            request: request.clone(),
                                            option_id: Some(option_id.clone()),
                                        });
                                        cx.notify();
                                    },
                                )),
                            );
                        }
                    }
                } else if c.link == LinkState::Stopped {
                    composer = div().p(px(14.)).child(
                        action("chat-start", "Start session", true).on_click(cx.listener(
                            |s, _, _, cx| {
                                s.subscribe_chat(true, None);
                                cx.notify()
                            },
                        )),
                    );
                } else {
                    composer = div()
                        .p(px(14.))
                        .child(hint(if c.link == LinkState::Starting {
                            "Connecting to session…"
                        } else {
                            "Session unavailable"
                        }));
                }
            }
        }
        panel
            .child(
                div()
                    .id("thread")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&c.scroll)
                    .child(body),
            )
            .when(
                pending.is_some_and(|p| !p.waiting && p.text == c.draft.read(cx).value()),
                |panel| {
                    panel.child(div().px(px(14.)).child(hint(
                        "Send unconfirmed. Check the conversation before resending.",
                    )))
                },
            )
            .child(composer)
    }
}

fn bubble(author: &str, text: String) -> Div {
    let own = author == "You";
    div().flex().when(own, |d| d.justify_end()).child(
        div()
            .min_w_0()
            .max_w(relative(0.92))
            .rounded(px(16.))
            .when(own, |d| d.rounded_br(px(5.)))
            .when(!own, |d| d.rounded_bl(px(5.)))
            .px(px(14.))
            .py(px(10.))
            .bg(rgb(if own { STROKE } else { SURFACE }))
            .child(
                div()
                    .text_color(rgb(if own { TEXT } else { MUTED }))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb(px(4.))
                    .child(author.to_owned()),
            )
            .child(div().text_size(px(15.)).line_height(px(22.)).child(text)),
    )
}

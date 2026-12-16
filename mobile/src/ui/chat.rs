//! Chat is a separate, short-lived subscription to the selected server. Back
//! closes the viewer, never the remote agent. Only an explicit Start launches it.
mod transcript;
mod view;

use super::{controls::multiline, *};
use outpost_client::chat::{Chat, key};
use outpost_protocol::chat::{
    ChatClientMessage as Command, ChatEntryBody as Entry, ChatServerMessage as Event, *,
};

#[derive(Clone, PartialEq, Eq, Hash)]
enum Thread {
    Direct(String, String),
    Channel(String),
}
struct Conversation {
    thread: Thread,
    title: String,
    draft: Field<TextBoxState>,
    scroll: ScrollHandle,
    journal: ChatJournal,
    link: LinkState,
    messages: Vec<ChannelMessage>,
    more: bool,
    loading: Option<String>,
    limit: usize,
}
impl Conversation {
    fn matches(&self, target: &str, session: &str) -> bool {
        matches!(&self.thread, Thread::Direct(t, s) if t == target && s == session)
    }
    fn follow(&self) {
        if self.scroll.max_offset().y + self.scroll.offset().y < px(64.) {
            self.scroll.scroll_to_bottom()
        }
    }
}

// The conversation view may close before the server answers. The request ID
// doubles as the protocol's deduplication key for an explicit retry.
struct Submission {
    id: String,
    text: String,
    waiting: bool,
}

#[derive(Default)]
pub(super) struct Chats {
    socket: Option<Chat>,
    reader: Option<Task<()>>,
    connected: bool,
    sessions: Vec<ChatSession>,
    channels: Vec<ChannelView>,
    active: Option<Conversation>,
    drafts: HashMap<Thread, String>,
    pending: HashMap<Thread, Submission>,
}

impl Chats {
    fn disconnect(&mut self) {
        self.socket = None;
        self.connected = false;
        for pending in self.pending.values_mut() {
            pending.waiting = false;
        }
    }

    fn confirm(&mut self, thread: &Thread, cx: &mut App) {
        let Some(sent) = self.pending.remove(thread) else {
            return;
        };
        if let Some(c) = self.active.as_mut().filter(|c| c.thread == *thread) {
            if c.draft.read(cx).value() == sent.text {
                c.draft.update(cx, |d, cx| d.clear(cx));
                c.scroll.scroll_to_bottom();
            }
        } else if self.drafts.get(thread) == Some(&sent.text) {
            self.drafts.remove(thread);
        }
    }

    // On re-opening, the server's journal can confirm a send even if the
    // socket was closed before its result arrived.
    fn check_history(&mut self, cx: &mut App) {
        let Some(c) = self.active.as_ref() else {
            return;
        };
        let Some(sent) = self.pending.get(&c.thread) else {
            return;
        };
        let found = match c.thread {
            Thread::Direct(..) => c.journal.entries().iter().any(|e| {
                matches!(
                    &e.body, Entry::Queued { key: Some(key), .. } if key == &sent.id
                )
            }),
            Thread::Channel(_) => c.messages.iter().any(|m| m.key.as_ref() == Some(&sent.id)),
        };
        if found {
            self.confirm(&c.thread.clone(), cx);
        }
    }
}

impl Phone {
    pub(super) fn open_chat(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.page = Page::Chat;
        self.connect_chat(cx)
    }

    fn connect_chat(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        self.notice = None;
        self.chat.disconnect();
        self.chat.reader = None;
        self.run(
            async move { account.chat() },
            |s, socket, cx| {
                let rx = socket.events.clone();
                s.chat.socket = Some(socket);
                s.chat.reader = Some(cx.spawn(async move |this, cx| {
                    while let Ok(event) = rx.recv().await {
                        let result = this.update(cx, |s, cx| {
                            match event {
                                Ok(Event::Closed { message, .. }) => s.chat_disconnected(message),
                                Ok(message) => s.chat_event(message, cx),
                                Err(error) => s.chat_disconnected(error.message),
                            }
                            cx.notify();
                            s.chat.socket.is_some()
                        });
                        if !matches!(result, Ok(true)) {
                            return;
                        }
                    }
                    let _ = this.update(cx, |s, cx| {
                        s.chat_disconnected("Chat disconnected.".into());
                        cx.notify()
                    });
                }));
            },
            cx,
        )
    }
    fn chat_disconnected(&mut self, message: String) {
        self.chat.disconnect();
        if let Some(c) = &mut self.chat.active {
            c.loading = None;
            c.link = LinkState::Unavailable;
        }
        self.notice = Some(message);
    }
    fn command(&mut self, cmd: Command) -> bool {
        let Some(socket) = &self.chat.socket else {
            return false;
        };
        if let Err(e) = socket.send(cmd) {
            self.chat_disconnected(e.message);
            return false;
        }
        true
    }
    fn chat_event(&mut self, message: Event, cx: &mut Context<Self>) {
        let chat = &mut self.chat;
        match message {
            Event::Hello {
                protocol, channels, ..
            } => {
                if protocol != CHAT_PROTOCOL_VERSION {
                    return self.chat_disconnected("Unsupported chat version.".into());
                }
                chat.connected = true;
                chat.channels = channels;
                self.subscribe_chat(false, None);
            }
            Event::Sessions { sessions, .. } => chat.sessions = sessions,
            Event::Channel { channel } => {
                chat.channels.retain(|v| v.channel.id != channel.channel.id);
                chat.channels.push(channel);
            }
            Event::ChannelRemoved { channel_id } => {
                chat.channels.retain(|v| v.channel.id != channel_id);
                let thread = Thread::Channel(channel_id);
                chat.drafts.remove(&thread);
                chat.pending.remove(&thread);
                if chat.active.as_ref().is_some_and(|c| c.thread == thread) {
                    chat.active = None;
                }
            }
            Event::Message { message } => {
                if let Some(c) = &mut chat.active
                    && matches!(&c.thread, Thread::Channel(id) if id == &message.channel_id)
                    && !c.messages.iter().any(|m| m.id == message.id)
                {
                    c.follow();
                    c.messages.push(message);
                    chat.check_history(cx);
                }
            }
            Event::Link {
                target_id,
                session_id,
                state,
                message,
            } => {
                if let Some(c) = chat
                    .active
                    .as_mut()
                    .filter(|c| c.matches(&target_id, &session_id))
                {
                    c.link = state;
                    self.notice = message;
                }
            }
            Event::Journal {
                target_id,
                session_id,
                journal,
                ..
            } => {
                if let Some(c) = chat
                    .active
                    .as_mut()
                    .filter(|c| c.matches(&target_id, &session_id))
                {
                    c.journal.load(journal);
                    c.link = LinkState::Live;
                    c.scroll.scroll_to_bottom();
                    self.notice = None;
                    chat.check_history(cx);
                }
            }
            Event::Entry {
                target_id,
                session_id,
                entry,
            } => {
                if let Some(c) = chat
                    .active
                    .as_mut()
                    .filter(|c| c.matches(&target_id, &session_id) && c.link == LinkState::Live)
                {
                    c.follow();
                    if !c.journal.accept(entry) {
                        self.subscribe_chat(false, None);
                    }
                }
            }
            Event::Result {
                id,
                ok,
                message,
                data,
                ..
            } => {
                if let Some((thread, sent)) =
                    chat.pending.iter_mut().find(|(_, send)| send.id == id)
                {
                    if ok {
                        let thread = thread.clone();
                        chat.confirm(&thread, cx);
                        return;
                    }
                    sent.waiting = false;
                    if chat.active.as_ref().is_none_or(|c| &c.thread != thread) {
                        return;
                    }
                }
                if !ok {
                    self.notice = Some(message.unwrap_or_else(|| "Chat request failed.".into()));
                }
                let Some(c) = &mut chat.active else { return };
                if c.loading.as_ref() == Some(&id) {
                    c.loading = None;
                    if !ok && matches!(c.thread, Thread::Direct(..)) {
                        c.link = LinkState::Unavailable;
                    }
                    if ok && let Some(mut data) = data {
                        c.more = data["more"] == true;
                        if let Ok(mut page) =
                            serde_json::from_value::<Vec<ChannelMessage>>(data["messages"].take())
                        {
                            let initial = c.messages.is_empty();
                            page.retain(|m| !c.messages.iter().any(|p| p.id == m.id));
                            page.append(&mut c.messages);
                            c.messages = page;
                            if initial {
                                c.scroll.scroll_to_bottom();
                            }
                            chat.check_history(cx);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn choose_chat(&mut self, thread: Thread, title: String, cx: &mut Context<Self>) {
        self.notice = None;
        let saved = self.chat.drafts.remove(&thread).unwrap_or_default();
        let draft = multiline("Write a message", &saved, CHAT_MAX_TEXT, 2, cx);
        cx.observe(&draft, |_, _, cx| cx.notify()).detach();
        self.chat.active = Some(Conversation {
            thread,
            title,
            draft,
            scroll: ScrollHandle::new(),
            journal: ChatJournal::default(),
            link: LinkState::Starting,
            messages: vec![],
            more: false,
            loading: None,
            limit: 50,
        });
        self.subscribe_chat(false, None);
        cx.notify();
    }
    fn subscribe_chat(&mut self, start: bool, before: Option<String>) {
        let Some(c) = &mut self.chat.active else {
            return;
        };
        let id = key();
        let command = match c.thread.clone() {
            Thread::Direct(target_id, session_id) => {
                c.link = LinkState::Starting;
                c.loading = Some(id.clone());
                Command::Open {
                    id,
                    target_id,
                    session_id,
                    start,
                }
            }
            Thread::Channel(channel_id) => {
                if before.is_none() {
                    c.messages.clear();
                }
                c.loading = Some(id.clone());
                Command::ChannelHistory {
                    id,
                    channel_id,
                    before,
                }
            }
        };
        self.command(command);
    }
    pub(super) fn close_chat(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.notice = None;
        if let Some(c) = self.chat.active.take() {
            let text = c.draft.read(cx).value();
            if !text.is_empty() {
                self.chat.drafts.insert(c.thread.clone(), text.to_owned());
            }
            self.command(match c.thread {
                Thread::Direct(target_id, session_id) => Command::Close {
                    target_id,
                    session_id,
                },
                Thread::Channel(channel_id) => Command::ChannelRead { channel_id },
            });
        } else {
            self.chat.reader = None;
            self.chat.disconnect();
            self.job = None;
            self.page = Page::Sessions;
        }
        cx.notify();
    }
    fn send_chat(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = &mut self.chat.active else {
            return;
        };
        let pending = self.chat.pending.get(&c.thread);
        if pending.is_some_and(|p| p.waiting)
            || !self.chat.connected
            || self.editor.marked
            || c.draft
                .update(cx, |edit, cx| edit.marked_text_range(w, cx).is_some())
        {
            return;
        }
        let text = c.draft.read(cx).value().to_owned();
        if text.trim().is_empty() {
            return;
        }
        let id = pending
            .filter(|sent| sent.text == text)
            .map_or_else(key, |sent| sent.id.clone());
        self.chat.pending.insert(
            c.thread.clone(),
            Submission {
                id: id.clone(),
                text: text.clone(),
                waiting: true,
            },
        );
        let cmd = match c.thread.clone() {
            Thread::Channel(channel_id) => Command::ChannelPost {
                key: id.clone(),
                id,
                channel_id,
                text,
                files: vec![],
            },
            Thread::Direct(target_id, session_id) => Command::Prompt {
                key: id.clone(),
                id,
                target_id,
                session_id,
                text,
                files: vec![],
            },
        };
        self.notice = None;
        self.command(cmd);
        cx.notify()
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{Event, Phone, Submission, Thread};
    use gpui::TestAppContext;

    #[test]
    fn late_receipts_follow_the_thread_and_preserve_edits() {
        let mut app = TestAppContext::single();
        app.update(crate::ui::init);
        app.add_window(Phone::empty)
            .update(&mut app, |s, w, cx| {
                let first = Thread::Channel("one".into());
                let other = Thread::Channel("two".into());
                let accepted = |id: &str| Event::Result {
                    id: id.into(),
                    ok: true,
                    message: None,
                    data: None,
                    details: Default::default(),
                };
                s.choose_chat(first.clone(), "one".into(), cx);
                let editor = s.chat.active.as_ref().unwrap().draft.clone();
                editor.update(cx, |d, cx| d.set_value("sent", cx));
                s.chat.pending.insert(
                    first.clone(),
                    Submission {
                        id: "a".into(),
                        text: "sent".into(),
                        waiting: true,
                    },
                );
                s.close_chat(w, cx);
                assert_eq!(s.chat.drafts[&first], "sent");
                s.choose_chat(other.clone(), "two".into(), cx);
                let editor = s.chat.active.as_ref().unwrap().draft.clone();
                editor.update(cx, |d, cx| d.set_value("sent", cx));
                s.chat_event(accepted("a"), cx);
                assert!(!s.chat.drafts.contains_key(&first));
                assert_eq!(editor.read(cx).value(), "sent");

                s.chat.pending.insert(
                    other,
                    Submission {
                        id: "b".into(),
                        text: "sent".into(),
                        waiting: true,
                    },
                );
                editor.update(cx, |d, cx| d.set_value("next prompt", cx));
                s.chat_event(accepted("b"), cx);
                assert_eq!(editor.read(cx).value(), "next prompt");
                assert!(s.chat.pending.is_empty());
            })
            .unwrap();
    }
}

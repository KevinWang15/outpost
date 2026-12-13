//! Bridge the UI thread and the async client. Replacing a task drops its
//! receiver, so stale requests can't navigate or change the current view.
use super::*;
use outpost_client::{ServiceError, ServiceEvent, error::Result};
use std::sync::LazyLock;
use tokio::runtime::Runtime;

pub(super) static CLIENT: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("mobile network runtime")
});

impl Phone {
    pub(super) fn run<T: Send + 'static>(
        &mut self,
        future: impl Future<Output = Result<T>> + Send + 'static,
        finish: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let job = CLIENT.spawn(future);
        self.notice = None;
        self.job = Some(cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|_| Err(ServiceError::new("Connection interrupted. Try again.")));
            let _ = this.update(cx, |s, cx| {
                s.job = None;
                match result {
                    Ok(value) => finish(s, value, cx),
                    Err(err) => s.notice = Some(err.message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open_browser(&mut self, cx: &mut Context<Self>) {
        if let (Some(login), Some(browser)) = (&self.signing_in, self.platform) {
            self.notice = (!(browser.open)(&login.url, cx))
                .then(|| "Could not open your browser. Try again.".to_owned());
            cx.notify();
        }
    }

    pub(super) fn connect(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() || self.storing {
            return;
        }
        self.dismiss_keyboard(w, cx);
        if self.signing_in.is_some() {
            self.open_browser(cx);
            return;
        }
        let address = self.address.read(cx).value().trim().to_owned();
        if address.is_empty() {
            self.address.read(cx).focus_handle(cx).focus(w, cx);
            w.request_virtual_keyboard();
            return;
        }
        self.run(
            SignIn::start(address),
            |s, login, cx| {
                s.signing_in = Some(login);
                s.open_browser(cx);
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(outpost_client::auth::AUTHORIZATION_LIFETIME)
                        .await;
                    let _ = this.update(cx, |s, cx| {
                        if s.signing_in.as_ref().is_some_and(SignIn::expired) {
                            s.signing_in = None;
                            s.notice = Some("Sign-in expired. Connect again.".into());
                            cx.notify();
                        }
                    });
                })
                .detach();
            },
            cx,
        )
    }

    pub(super) fn login_callback(
        &mut self,
        link: &str,
        dismiss_browser: fn(),
        cx: &mut Context<Self>,
    ) {
        let Some(code) = self.signing_in.as_ref().and_then(|req| req.code(link)) else {
            return;
        };
        dismiss_browser();
        let login = self.signing_in.take().unwrap();
        self.run(
            login.finish(code),
            |s, account, cx| {
                s.save_login(account, cx);
            },
            cx,
        );
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        self.run(
            async move { account.catalogue().await },
            |s, list, _| {
                s.notice = s.notice.take().or_else(|| list.errors.first().cloned());
                s.catalogue = list;
            },
            cx,
        )
    }

    pub(super) fn logout(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        let account = self.account.take();
        self.page = Page::Welcome;
        self.job = None;
        self.notice = None;
        self.catalogue = Catalogue::default();
        self.filter.update(cx, |s, cx| s.clear(cx));
        self.drafts.clear();
        self.draft = Self::new_editor(true, cx);
        self.forget_login(account, cx);
        cx.notify();
    }

    pub(super) fn open(&mut self, choice: SessionChoice, w: &mut Window, cx: &mut Context<Self>) {
        self.job = None;
        self.dismiss_keyboard(w, cx);
        self.enter_session(choice, StartPolicy::AttachOnly, cx);
    }

    pub(super) fn enter_session(
        &mut self,
        choice: SessionChoice,
        start: StartPolicy,
        cx: &mut Context<Self>,
    ) {
        self.page = Page::Terminal;
        self.reset_view();
        self.screen = Screen::default();
        let (prior, uncertain) = self.drafts.remove(&choice.id).unwrap_or_default();
        self.draft = Self::new_editor(true, cx);
        self.draft.update(cx, |edit, cx| edit.set_value(prior, cx));
        self.selected = Some(choice);
        self.attach(start, cx);
        if uncertain {
            self.notice = Some(crate::live::UNCONFIRMED.into());
        }
    }

    pub(super) fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.attach(StartPolicy::AttachOnly, cx);
    }

    fn attach(&mut self, start: StartPolicy, cx: &mut Context<Self>) {
        if self.job.is_some() || self.storing {
            return;
        }
        self.notice = None;
        if let Some(live) = &mut self.live {
            live.reconnect(start);
            cx.notify();
            return;
        }
        let (Some(account), Some(choice)) = (self.account.clone(), &self.selected) else {
            return;
        };
        self.run(
            Live::open(account, choice.session.clone(), start),
            |s, (live, events), cx| {
                s.live = Some(live);
                s.stream = Some(cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        let result = this.update(cx, |s, cx| {
                            s.receive(event, cx);
                            // Coalesce small bursts but yield between batches of a long restore.
                            for _ in 0..7 {
                                let Ok(event) = events.try_recv() else { break };
                                s.receive(event, cx);
                            }
                            cx.notify();
                        });
                        if result.is_err() {
                            break;
                        }
                        if !events.is_empty() {
                            cx.background_executor()
                                .timer(Duration::from_millis(1))
                                .await;
                        }
                    }
                }));
            },
            cx,
        );
    }

    fn receive(&mut self, event: ServiceEvent, cx: &mut Context<Self>) {
        if let ServiceEvent::InlineImage { id, mime, data, .. } = event {
            self.decode_inline(id, mime, data, cx);
            return;
        }
        if let ServiceEvent::Json(v) = &event {
            if v["event"] == "inlineImageFailed"
                && let Some(id) = v["id"].as_str()
            {
                self.images
                    .insert(id.to_owned(), super::terminal::ImageState::Failed);
            }
            if v["event"] == "session"
                && let Some(title) = v["title"].as_str()
                && let Some(selected) = &mut self.selected
            {
                selected.title = title.to_owned();
            }
        }
        let output = matches!(
            event,
            ServiceEvent::Output { .. }
                | ServiceEvent::Geometry { .. }
                | ServiceEvent::Clear { .. }
                | ServiceEvent::Checkpoint { .. }
        );
        if let Some(live) = &mut self.live
            && let Some(text) = live.apply(&mut self.screen, event)
        {
            if self.draft.read(cx).value() == text {
                self.draft.update(cx, |editor, cx| editor.clear(cx));
            }
            self.viewport = Viewport::default();
        }
        if output {
            self.output_changed(cx);
        }
    }

    pub(super) fn back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.set_tool(Tool::None, w, cx);
        self.job = None;
        self.stream = None;
        self.playback = None;
        if let Some(selected) = self.selected.take() {
            let text = self.draft.read(cx).value().to_owned();
            if !text.is_empty() {
                let uncertain = self
                    .live
                    .as_ref()
                    .is_some_and(|l| l.submitting || l.message.is_some());
                self.drafts.insert(selected.id, (text, uncertain));
            }
        }
        self.live = None;
        self.images.clear();
        self.screen = Screen::default();
        self.notice = None;
        self.page = if self.account.is_some() {
            self.refresh(cx);
            Page::Sessions
        } else {
            Page::Welcome
        };
        cx.notify();
    }
}

//! Bridge the UI thread and the async client. Replacing a task drops its
//! receiver, so stale requests can't navigate or change the current view.
use super::*;
#[cfg(target_family = "wasm")]
pub(super) use crate::web::Tasks as CLIENT;
use outpost_client::{ServiceError, ServiceEvent, error::Result};

#[cfg(not(target_family = "wasm"))]
pub(super) static CLIENT: std::sync::LazyLock<tokio::runtime::Runtime> =
    std::sync::LazyLock::new(|| {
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
            if self.editor.native.is_none() {
                w.request_virtual_keyboard();
            }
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

    pub(super) fn open(&mut self, choice: SessionChoice, w: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Split {
            self.open_second(choice, w, cx);
            return;
        }
        if self.selected.is_some() {
            self.leave_terminal(w, cx);
        }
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
        if let Some(owner) = self.owner(&choice) {
            self.activate_server(owner);
        }
        self.alerts.activity.dismiss(&choice.id);
        self.page = Page::Terminal;
        self.reset_view();
        self.screen = Screen::default();
        self.screen.set_history(self.preferences.history);
        let (prior, uncertain) = self.drafts.remove(&choice.id).unwrap_or_default();
        self.draft = Self::new_editor(true, cx);
        self.draft.update(cx, |edit, cx| edit.set_value(prior, cx));
        self.recent.visit(&choice.id);
        self.selected = Some(choice);
        self.queue_recent(cx);
        self.attach(start, cx);
        if uncertain {
            self.notice = Some(crate::live::UNCONFIRMED.into());
        }
    }

    pub(super) fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.attach(StartPolicy::AttachOnly, cx);
    }

    pub(super) fn attach(&mut self, start: StartPolicy, cx: &mut Context<Self>) {
        self.ime = Default::default();
        if self.job.is_some() {
            return;
        }
        self.notice = None;
        if let Some(live) = &mut self.live
            && live.has_pane()
        {
            live.reconnect(start);
            cx.notify();
            return;
        }
        // A failed checkpoint retires the entire pane and its event queue.
        self.stream = None;
        self.live = None;
        let (Some(account), Some(choice)) = (self.account.clone(), &self.selected) else {
            return;
        };
        self.run(
            Live::open(
                account.with_history(self.preferences.history),
                choice.session.clone(),
                start,
            ),
            |s, (live, events), cx| {
                s.live = Some(live);
                s.stream = Some(cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        let result = this.update(cx, |s, cx| {
                            // A PTY write may be one character or a full screen. Limit
                            // time on the UI thread independently of packet boundaries.
                            let start = web_time::Instant::now();
                            s.receive(event, cx);
                            while start.elapsed() < Duration::from_millis(4) {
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
        if let ServiceEvent::Preview {
            id,
            kind,
            mime,
            data,
            ..
        } = event
        {
            self.preview_ready(id, kind, mime, data, cx);
            return;
        }
        if let ServiceEvent::InlineImage { id, mime, data, .. } = event {
            self.decode_inline(id, mime, data, cx);
            return;
        }
        if let ServiceEvent::Json(v) = &event {
            self.file_event(v);
            match v["event"].as_str() {
                Some("browser") => {
                    self.link = v["url"]
                        .as_str()
                        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
                        .map(str::to_owned);
                }
                Some("deliveries") => {
                    self.waiting = v["waiting"].as_u64().filter(|n| *n > 0).map(|n| {
                        let reason = match v["reason"].as_str() {
                            Some("manual") => " · Manual",
                            Some("busy") => " · Agent busy",
                            Some("draft") => " · Draft",
                            Some("typing") => " · Typing",
                            _ => "",
                        };
                        format!("Deliver waiting message ({n}){reason}")
                    });
                }
                Some("connection") => {
                    self.waiting = None;
                    self.keyboard = Default::default();
                    self.ime = Default::default();
                }
                _ => {}
            }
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
                | ServiceEvent::Checkpoint {
                    part: outpost_protocol::terminal::Checkpoint::End { .. },
                    ..
                }
        );
        if let Some(live) = &mut self.live
            && let Some(text) = live.apply(&mut self.screen, event)
        {
            if self.draft.read(cx).value() == text {
                self.draft.update(cx, |editor, cx| editor.clear(cx));
                self.queue_recent(cx);
            }
            self.viewport = Viewport::default();
        }
        self.sync_draft(cx);
        if self.screen.ready
            && let Some(key) = self.selected.as_ref().map(|v| &v.id)
            && let Some((viewport, zoom)) = self.recent.positions.get(key).copied()
        {
            if viewport.near_history_start(&self.screen.viewer)
                && let Some(live) = &self.live
            {
                live.load_history(&mut self.screen, true);
            }
            if !self.screen.loading_history {
                self.recent.positions.remove(key);
                self.viewport = viewport;
                self.zoom = zoom;
            }
        }
        if output {
            self.output_changed(cx);
        }
    }

    pub(super) fn sync_draft(&mut self, cx: &App) {
        if let Some(live) = &mut self.live {
            live.draft(!self.draft.read(cx).value().is_empty());
        }
    }

    pub(super) fn leave_terminal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.set_tool(Tool::None, w, cx);
        self.detach_terminal(cx);
    }

    pub(super) fn detach_terminal(&mut self, cx: &mut Context<Self>) {
        self.close_second(cx);
        self.close_editor(cx);
        self.job = None;
        self.stream = None;
        self.todo = None;
        self.files = Default::default();
        self.link = None;
        self.waiting = None;
        self.creation = None;
        self.playback = None;
        if let Some(selected) = self.selected.take() {
            let text = self.draft.read(cx).value().to_owned();
            self.recent
                .positions
                .insert(selected.id.clone(), (self.viewport, self.zoom));
            if !text.is_empty() {
                let uncertain = self
                    .live
                    .as_ref()
                    .is_some_and(|l| l.submitting || l.message.is_some());
                self.drafts.insert(selected.id, (text, uncertain));
            }
        }
        self.queue_recent(cx);
        self.live = None;
        self.photo = None;
        self.images.clear();
        self.screen = Screen::default();
        self.notice = None;
    }

    pub(super) fn back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.parent.is_some() {
            self.close_from_second(w, cx);
            return;
        }
        self.leave_terminal(w, cx);
        self.alerts.clear_banners();
        self.page = if self.account.is_some() {
            self.refresh(cx);
            Page::Sessions
        } else {
            Page::Welcome
        };
        cx.notify();
    }
}

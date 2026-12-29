use super::*;
use crate::service::ServiceEvent;

impl Workspace {
    pub(crate) fn service_event(
        &mut self,
        event: ServiceEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ServiceEvent::Output { pane, data } => {
                if let Some(p) = self.remote.get(&pane).and_then(|id| self.panes.get(id)).cloned() {
                    p.update(cx, |p, cx| p.feed(&data, cx));
                }
            }
            ServiceEvent::Checkpoint { pane, part } => {
                if let Some(p) = self.remote.get(&pane).and_then(|id| self.panes.get(id)).cloned() {
                    p.update(cx, |p, cx| p.apply_checkpoint(&part, cx));
                }
            }
            ServiceEvent::Geometry { pane, cols, rows } => {
                if let Some(p) = self.remote.get(&pane).and_then(|id| self.panes.get(id)).cloned() {
                    p.update(cx, |p, cx| {
                        p.geometry(cols, rows);
                        cx.notify();
                    });
                }
            }
            ServiceEvent::Clear { pane } => {
                if let Some(p) = self.remote.get(&pane).and_then(|id| self.panes.get(id)).cloned() {
                    p.update(cx, |p, cx| {
                        p.clear_screen(false, cx);
                        cx.notify();
                    });
                }
            }
            ServiceEvent::Barrier { pane, seq } => {
                if let Some(b) = &self.bridge {
                    b.ack(pane, seq);
                }
            }
            ServiceEvent::InlineImage { pane, id, mime, data } => {
                if let Some(p) = self.remote.get(&pane).and_then(|id| self.panes.get(id)).cloned() {
                    p.update(cx, |p, cx| p.inline_image_loaded(id, mime, data, cx));
                }
            }
            ServiceEvent::Preview { pane, id, kind, mime, data } => {
                self.preview_bytes_event(pane, id, kind, mime, data, cx);
            }
            ServiceEvent::Json(e) => self.event(e, w, cx),
        }
    }

    pub(crate) fn event(&mut self, e: Value, w: &mut Window, cx: &mut Context<Self>) {
        let kind = e["event"].as_str().unwrap_or("");
        let n = e["pane"].as_u64().unwrap_or(0);
        match kind {
            "prefs" => {
                let previous_lines = self.prefs.scrollback_lines;
                self.prefs = Preferences::from_event(&e);
                if self.prefs.scrollback_lines != previous_lines {
                    self.sync_history_input(cx);
                }
                self.apply_preferences(cx);
                if self.startup_local && self.panes.is_empty() {
                    self.startup_local = false;
                    self.local(None, w, cx)
                }
            }
            "accounts" => {
                self.accounts = e;
                self.picker.refreshing = false;
                self.sync_pane_pending_prompts(cx);
                if self.page == Page::SessionForm {
                    if !items(&self.accounts["accounts"]).iter().any(|a| {
                        a["origin"] == self.form.origin
                            && a["account"]["id"] == self.form.account_id
                            && a["canCreate"] == true
                    }) {
                        self.form.busy = false;
                        let editing = self.form.editing.take().is_some();
                        self.show(Page::Home, w, cx);
                        let (title, message) = if editing {
                            (
                                "Could not edit the session",
                                "You are signed out of its server. Sign in to it again to edit the session.",
                            )
                        } else {
                            (
                                "Could not create the session",
                                "You are signed out of that server. Choose a signed-in account to create a session.",
                            )
                        };
                        self.show_error(title, message, w, cx);
                    } else {
                        self.sync_server_select(cx);
                    }
                }
            }
            "paneRemoved" => {
                if let Some(&id) = self.remote.get(&n) {
                    let selected = self.tabs.get(self.current).is_some_and(|t| t.active == id);
                    self.dismiss_pane_alert(id, cx);
                    self.remove_pane(id);
                    if selected && self.page != Page::Home {
                        self.show(Page::Terminal, w, cx);
                    }
                }
            }
            "opened" => {
                if let Some(b) = self.bridge.clone() {
                    self.form.busy = false;
                    let fs = self.prefs.font_size;
                    let session_key = e["sessionKey"].as_str().map(str::to_owned);
                    let pending_prompts = e["pendingPrompts"]
                        .as_u64()
                        .map(|count| count as u32)
                        .unwrap_or_else(|| {
                            session_key
                                .as_deref()
                                .map(|key| self.session_pending_prompts(key, cx))
                                .unwrap_or(0)
                        });
                    let p = cx.new(|cx| {
                        let mut pane = Pane::remote(
                            b,
                            n,
                            strval(&e, "title"),
                            strval(&e, "server"),
                            fs,
                            w,
                            cx,
                        );
                        pane.mark = AgentMark::get(e["tool"].as_str());
                        pane.session_key = session_key;
                        pane.pending_prompts = pending_prompts;
                        pane
                    });
                    // A reopened tab kept this session's place; otherwise it is a new tab.
                    let p = match e["slot"].as_u64() {
                        Some(slot) => match self.reopen_attached(slot, n, p, w, cx) {
                            Ok(()) => return,
                            Err(p) => p,
                        },
                        None => p,
                    };
                    let id = self.insert(p, w, cx);
                    self.remote.insert(n, id);
                }
            }
            "upload" => {
                if let Some(p) = self.remote.get(&n).and_then(|id| self.panes.get(id)) {
                    let progress = (e["done"] != true).then(|| crate::terminal::UploadProgress {
                        name: strval(&e, "name"),
                        index: e["index"].as_u64().unwrap_or(0) as usize,
                        count: e["count"].as_u64().unwrap_or(1) as usize,
                        sent: e["sent"].as_u64().unwrap_or(0),
                        total: e["total"].as_u64().unwrap_or(0),
                    });
                    p.update(cx, |p, cx| {
                        p.upload = progress;
                        cx.notify();
                    });
                }
            }
            "reopened" => {
                if let Some(slot) = e["slot"].as_u64() {
                    self.reopen_skipped(slot, w, cx);
                }
            }
            "select" => {
                self.split_at = None;
                self.form.busy = false;
                w.activate_window();
                if let Some(&id) = self.remote.get(&n) {
                    self.select(id, w, cx)
                }
            }
            "trust" => {
                self.startup_cloak = false;
                self.startup_hint = false;
                let answer = w.prompt(
                    PromptLevel::Warning,
                    "Trust this Outpost server?",
                    Some(&strval(&e, "origin")),
                    &["Cancel", "Trust server"],
                    cx,
                );
                let id = e["id"].clone();
                let b = self.bridge.clone();
                cx.spawn(async move |_, _| {
                    let yes = answer.await == Ok(1);
                    if let Some(b) = b {
                        b.call(json!({"op":"answer","id":id,"answer":yes}))
                    }
                })
                .detach();
            }
            "browser" => {
                let url = strval(&e, "url");
                if url.starts_with("https://") || url.starts_with("http://") {
                    cx.open_url(&url)
                }
            }
            "fileSaved" => {
                if let Some(path) = e["path"].as_str() {
                    self.file_saved(self.remote.get(&n).copied(), path.as_ref(), cx);
                }
            }
            "notice" => {
                let pane_id = self.remote.get(&n).copied();
                if let Some(id) = pane_id {
                    self.clear_pane_sticky_toast(id);
                }
                let active_pane = self.tabs.get(self.current).map(|t| t.active);
                if pane_id.is_none() || pane_id == active_pane {
                    self.show_toast(pane_id, strval(&e, "message"), false, cx);
                }
            }
            "error" if e["slot"].is_u64() => {
                let slot = e["slot"].as_u64().unwrap_or(0);
                self.reopen_failed(slot, &strval(&e, "message"), w, cx);
            }
            "error" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.clear_pane_sticky_toast(id);
                    if let Some(p) = self.panes.get(&id) {
                        p.update(cx, |p, _| p.sending = false);
                    }
                }
                self.form.busy = false;
                self.picker.refreshing = false;
                let error_message = strval(&e, "message");
                if self.startup_local && self.panes.is_empty() {
                    self.startup_local = false;
                    self.startup_cloak = false;
                    self.startup_hint = false;
                    self.local(None, w, cx);
                } else {
                    self.startup_cloak = false;
                    self.startup_hint = false;
                }
                if let Some(op @ ("proxies" | "saveProxy" | "removeProxy" | "testProxy")) = e["op"].as_str() {
                    self.proxy_failed(op);
                }
                if let Some(op @ ("providers" | "saveProvider" | "removeProvider")) = e["op"].as_str() {
                    self.provider_failed(op);
                }
                if e["code"] == "directory-missing" && self.page == Page::SessionForm {
                    self.confirm_directory_creation(w, cx);
                    return;
                }
                if self.page == Page::SessionForm {
                    if matches!(e["op"].as_str(), Some("targets" | "options")) {
                        self.form.lookup_failed = true;
                    }
                    // A field the error names is marked, unless Edit source shows a
                    // document in place of the fields.
                    if matches!(e["op"].as_str(), Some("create" | "saveSession" | "sessionSource"))
                        && !self.form.source_open
                    {
                        self.form.mark_field(e["field"].as_str(), &error_message, cx);
                    }
                    self.sync_machine_select(cx);
                    self.sync_tool_select(cx);
                }
                // Something the person did failed: say so in a window. Failures nobody
                // started, such as a background refresh, go to the status bar.
                match e["title"].as_str().filter(|t| !t.is_empty()) {
                    Some(title) => self.show_error(title, error_message, w, cx),
                    None => self.message = error_message,
                }
            }
            "targets"
                if self.form.origin == e["origin"] && self.form.account_id == e["accountId"] =>
            {
                self.form.targets = e["targets"].clone();
                let first = items(&self.form.targets)
                    .first()
                    .map(|t| strval(t, "id"))
                    .filter(|id| !id.is_empty());
                if self.form.target.is_empty()
                    && let Some(id) = first
                {
                    self.select_target(id, cx);
                } else {
                    self.sync_machine_select(cx);
                }
            }
            "templates" => self.handle_templates(&e, cx),
            "templatesError" => self.handle_templates_error(&e, cx),
            "templateSaved" => self.handle_template_saved(&e, cx),
            "templateSaveError" => self.handle_template_save_error(&e, cx),
            "options"
                if self.form.origin == e["origin"]
                    && self.form.account_id == e["accountId"]
                    && self.form.target == e["target"] =>
            {
                self.form.options = e;
                let pending_tool = self.form.pending_template_tool.take();
                let pending_proxy = self.form.pending_template_proxy.take();
                let pending_provider = self.form.pending_template_provider.take();
                if pending_tool.is_some()
                    || pending_proxy.is_some()
                    || pending_provider.is_some()
                {
                    self.reconcile_template_machine_choices(
                        pending_tool,
                        pending_proxy.unwrap_or_default(),
                        pending_provider.unwrap_or_default(),
                    );
                }
                let tools: Vec<&str> = items(&self.form.options["tools"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                // Edit session keeps the session's own tool, installed or not.
                if self.form.editing.is_none()
                    && (self.form.tool.is_empty() || !tools.contains(&self.form.tool.as_str()))
                {
                    self.form.tool = tools.first().copied().unwrap_or("").into();
                }
                self.sync_tool_select(cx);
            }
            "directories" => {
                self.handle_directory_suggestions(e);
                return;
            }
            "sessionSettings" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_settings(id, &e, cx);
                }
            }
            "sessionSaved" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_saved(id, &e, w, cx);
                }
            }
            "proxies" => self.handle_proxies(&e, cx),
            "proxySaved" => self.handle_proxy_saved(&e, cx),
            "proxyTested" => self.handle_proxy_tested(&e, cx),
            "providers" => self.handle_providers(&e, cx),
            "providerSaved" => self.handle_provider_saved(&e, cx),
            "startCommand" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_start_command(id, &e, cx);
                }
                return;
            }
            "sessionSource" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_source(id, &e, w, cx);
                }
            }
            "sessionSourceRead" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_source_read(id, &e, cx);
                }
            }
            "pendingPrompts" => {
                if let Some(&id) = self.remote.get(&n) {
                    let count = e["pendingPrompts"].as_u64().unwrap_or(0) as u32;
                    self.set_pane_pending_prompts(id, count, cx);
                }
            }
            "sessionTodo" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_todo(id, &e, cx);
                }
            }
            "sessionTodoSaved" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_todo_saved(id, &e, cx);
                }
            }
            "sessionTodoError" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_todo_error(id, &e, cx);
                }
            }
            "sessionInfo" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_info(id, &e, cx);
                }
            }
            "sessionInfoError" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_session_info_error(id, &e, cx);
                }
            }
            "pendingDeliveries" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_pending_deliveries(id, &e, cx);
                }
            }
            "pendingDeliveriesError" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_pending_deliveries_error(id, &e, cx);
                }
            }
            "pendingDeliveryDeleted" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_pending_delivery_deleted(id, &e, cx);
                }
            }
            "pendingDeliveryDeleteError" => {
                if let Some(&id) = self.remote.get(&n) {
                    self.handle_pending_delivery_delete_error(id, &e, cx);
                }
            }
            "submitted" => {
                if let Some(id) = self.remote.get(&n)
                    && let Some(p) = self.panes.get(id)
                {
                    let submitted = strval(&e, "text");
                    let matched = p.update(cx, |p, _| {
                        p.sending = false;
                        if p.draft == submitted {
                            p.draft.clear();
                            p.command("draft", json!({"active":false}));
                            true
                        } else {
                            false
                        }
                    });
                    if matched
                        && self.tabs.get(self.current).is_some_and(|t| t.active == *id)
                        && self.page == Page::Compose
                    {
                        self.show(Page::Terminal, w, cx)
                    }
                }
            }
            "fileProgress" | "previewFailed" => self.file_event(n, e, cx),
            "inlineImageFailed" => {
                if let Some(pane) = self.remote.get(&n).and_then(|id| self.panes.get(id)) {
                    let id = strval(&e, "id");
                    let retryable = e["retryable"].as_bool().unwrap_or(true);
                    pane.update(cx, |p, cx| p.inline_image_failed(id, retryable, cx));
                }
            }
            "filesChanged" => {
                if let Some(pane) = self.remote.get(&n).and_then(|id| self.panes.get(id)) {
                    pane.read(cx).command("files", json!({}));
                }
            }
            "files" => {
                if let Some(pane) = self.remote.get(&n).and_then(|id| self.panes.get(id)) {
                    pane.update(cx, |p, _| {
                        p.files = e["files"].clone();
                        p.file_previews.retain(items(&p.files));
                    });
                    if self.active().as_ref() == Some(pane)
                        && self
                            .files
                            .preview_id
                            .as_ref()
                            .is_some_and(|id| {
                                !files::is_inline_image(id)
                                    && !items(&e["files"]).iter().any(|f| f["id"] == *id)
                            })
                    {
                        self.files.preview_id = None;
                        self.set_preview(None);
                    }
                }
            }
            _ => {
                if let Some(&pane_id) = self.remote.get(&n)
                    && let Some(p) = self.panes.get(&pane_id).cloned()
                {
                    p.update(cx, |p, cx| {
                        match kind {
                            "connection" => {
                                let state = &e["state"];
                                let conn_kind = state["kind"].as_str().unwrap_or("");
                                p.connection = match conn_kind {
                                    "connected" => ConnectionState::Connected,
                                    "reconnecting" => ConnectionState::Reconnecting,
                                    "closed" => ConnectionState::Closed,
                                    _ => ConnectionState::Connecting,
                                };
                                p.restoring = p.connection != ConnectionState::Connected;
                                if p.connection == ConnectionState::Connected {
                                    p.grid_visible = true;
                                    p.command("files", json!({}));
                                    p.status.clear();
                                    p.retry_inline_images(cx);
                                } else {
                                    p.preparing_image = None;
                                    p.activity.clear();
                                    p.activity_blocked_kind = None;
                                    p.activity_progress = None;
                                    p.activity_detail = None;
                                    p.status = state["message"]
                                        .as_str()
                                        .filter(|m| !m.is_empty())
                                        .map(str::to_owned)
                                        .unwrap_or_else(|| match p.connection {
                                            ConnectionState::Connecting => "Connecting…".into(),
                                            ConnectionState::Reconnecting => "Reconnecting…".into(),
                                            ConnectionState::Closed => "Disconnected".into(),
                                            ConnectionState::Connected => String::new(),
                                        });
                                }
                            }
                            "session" => {
                                p.title = strval(&e, "title");
                                p.mark = AgentMark::get(e["tool"].as_str());
                            }
                            "deliveries" => {
                                p.waiting = e["waiting"].as_u64().unwrap_or(0);
                                p.waiting_reason = if p.waiting > 0 {
                                    e["reason"]
                                        .as_str()
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                } else {
                                    None
                                };
                            }
                            "activity" => {
                                p.activity = strval(&e["activity"], "state");
                                p.activity_blocked_kind = e["activity"]["blockedKind"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned);
                                p.activity_progress = e["activity"]["progress"]
                                    .as_u64()
                                    .and_then(|v| u8::try_from(v).ok())
                                    .filter(|&v| v <= 100);
                                p.activity_detail = e["activity"]["detail"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned);
                                p.activity_completion_id = e["activity"]["completionId"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned);
                                if let Some(seq) = e["seq"].as_u64() {
                                    p.ack(seq);
                                }
                            }
                            _ => return,
                        }
                        cx.notify()
                    });
                    if kind == "activity" {
                        self.sync_pane_alert(pane_id, &p, w, cx);
                    } else if kind == "deliveries" {
                        self.sync_open_pending_deliveries(pane_id, cx);
                    } else if kind == "connection"
                        && p.read(cx).connection == ConnectionState::Connected
                    {
                        self.sync_open_pending_deliveries(pane_id, cx);
                        if p.read(cx).active
                            || (w.is_window_active()
                                && self.page == Page::Terminal
                                && self
                                    .tabs
                                    .get(self.current)
                                    .is_some_and(|t| t.active == pane_id))
                        {
                            self.dismiss_pane_alert(pane_id, cx);
                        }
                    }
                }
            }
        }
        cx.notify()
    }
}

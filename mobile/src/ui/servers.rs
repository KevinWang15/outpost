//! Session inventory and machine selection across all signed-in servers.
use super::{connection::CLIENT, *};
use futures_util::{StreamExt, stream};
use outpost_client::catalogue::Target;

#[derive(Default)]
pub(super) struct Servers {
    pub machines: Vec<(Arc<Account>, Vec<Target>)>,
    pub scope: Option<Scope>,
    pub loading: Option<Task<()>>,
    pub refresh_turn: Option<Task<()>>,
}

// Start with the login order so names and filters don't depend on network timing.
impl FromIterator<Arc<Account>> for Servers {
    fn from_iter<T: IntoIterator<Item = Arc<Account>>>(servers: T) -> Self {
        Self {
            machines: servers
                .into_iter()
                .filter(|a| a.available())
                .map(|a| (a, vec![]))
                .collect(),
            ..Self::default()
        }
    }
}

pub(super) struct Scope {
    pub account: Arc<Account>,
    pub target: Option<Target>,
}

impl Phone {
    pub(super) fn owner(&self, v: &SessionChoice) -> Option<Arc<Account>> {
        self.servers
            .machines
            .iter()
            .find(|(a, _)| a.owns_session(&v.session))
            .map(|(a, _)| a.clone())
            .or_else(|| self.logins.servers().find(|a| a.owns_session(&v.session)))
    }
    pub(super) fn activate_server(&mut self, account: Arc<Account>) {
        if self
            .account
            .as_ref()
            .is_some_and(|a| a.same_workspace(&account))
        {
            return;
        }
        self.servers.scope = None;
        self.chat = Default::default();
        self.history = Default::default();
        self.catalogue.targets = self
            .servers
            .machines
            .iter()
            .find(|(a, _)| a.same_workspace(&account))
            .map(|(_, targets)| targets.clone())
            .unwrap_or_default();
        self.remember = self.logins.remembered(&account);
        self.logins.select(account.clone(), self.remember);
        self.account = Some(account);
    }
    pub(super) fn set_scope(&mut self, scope: Option<Scope>) {
        fn machine(scope: &Option<Scope>) -> Option<&str> {
            scope.as_ref()?.target.as_ref().map(|t| t.id.as_str())
        }
        if machine(&self.servers.scope) != machine(&scope) {
            self.history.clear_results();
        }
        self.catalogue_list.scroll_to_top();
        self.servers.scope = scope;
    }

    pub(super) fn in_scope(&self, choice: &SessionChoice) -> bool {
        self.servers.scope.as_ref().is_none_or(|s| {
            s.account.owns_session(&choice.session)
                && s.target
                    .as_ref()
                    .is_none_or(|m| m.id == choice.session.target_id)
        })
    }
    pub(super) fn choose_scope(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.page = Page::Scope;
        cx.notify();
    }

    pub(super) fn scope_bar(&self, scope: &Scope, cx: &mut Context<Self>) -> Div {
        let label = scope.target.as_ref().map_or_else(
            || scope.account.name().to_owned(),
            |m| format!("{} · {}", m.name, scope.account.name()),
        );
        div()
            .flex()
            .items_center()
            .mx(px(18.))
            .flex_shrink_0()
            .child(
                div()
                    .id("change-scope")
                    .role(Role::Button)
                    .aria_label(format!("Change filter, {label}"))
                    .h(px(44.))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(10.))
                    .px(px(8.))
                    .active(|d| d.bg(rgb(BORDER)))
                    .child(
                        lucide_icon(LucideIcon::ListFilter)
                            .size(px(17.))
                            .flex_shrink_0(),
                    )
                    .child(div().min_w_0().truncate().text_size(px(14.)).child(label))
                    .child(
                        lucide_icon(LucideIcon::ChevronDown)
                            .size(px(15.))
                            .flex_shrink_0()
                            .color(rgb(MUTED)),
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.choose_scope(w, cx))),
            )
            .child(self.button(
                "clear-scope",
                LucideIcon::X,
                "Clear server or machine filter",
                |s, w, cx| {
                    w.haptic_feedback(HapticFeedback::Selection);
                    s.set_scope(None);
                    cx.notify();
                },
                cx,
            ))
    }

    pub(super) fn scope_view(&self, cx: &mut Context<Self>) -> Div {
        let mut body = div().child(controls::standalone_row(
            controls::check(
                controls::row("all-servers", LucideIcon::Globe, "All servers"),
                self.servers.scope.is_none(),
            )
            .on_click(cx.listener(|s, _, w, cx| {
                s.set_scope(None);
                s.navigate_back(w, cx)
            })),
        ));
        for (index, (account, targets)) in self.servers.machines.iter().enumerate() {
            let mut list =
                mobile::grouped_list().title(format!("{} · {}", account.name(), account.server()));
            for target in std::iter::once(None).chain(targets.iter().cloned().map(Some)) {
                let owner = account.clone();
                let current = self.servers.scope.as_ref().is_some_and(|s| {
                    s.account.same_workspace(account)
                        && s.target.as_ref().map(|m| &m.id) == target.as_ref().map(|m| &m.id)
                });
                let name = target
                    .as_ref()
                    .map_or("All machines", |t| &t.name)
                    .to_owned();
                list = list.child(
                    controls::check(
                        controls::row(
                            SharedString::from(format!(
                                "scope-{index}-{}",
                                target.as_ref().map_or("", |m| &m.id)
                            )),
                            LucideIcon::Monitor,
                            name,
                        ),
                        current,
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.activate_server(owner.clone());
                        s.set_scope(Some(Scope {
                            account: owner.clone(),
                            target: target.clone(),
                        }));
                        s.navigate_back(w, cx)
                    })),
                );
            }
            body = body.child(div().mt(px(18.)).child(list));
        }
        self.panel("Filter sessions", cx)
            .child(controls::scroll("scope-scroll", body))
    }
}

impl Phone {
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load_catalogue(false, cx);
    }

    // Each server replaces its own snapshot as soon as it answers. Dropping the
    // UI task cancels reconciliation when a login changes or a new refresh starts.
    pub(super) fn load_catalogue(&mut self, silent: bool, cx: &mut Context<Self>) {
        if self.account.is_none() || self.parent.is_some() {
            return;
        }
        let revision = self.alerts.activity.revision();
        let servers: Vec<_> = self
            .servers
            .machines
            .iter()
            .map(|(s, _)| s.clone())
            .collect();
        let check = !silent && self.page == Page::Sessions;
        if check {
            self.notice = None;
        }
        let gateways: Vec<_> = self
            .logins
            .0
            .iter()
            .filter(|(login, _)| check && login.is_gateway())
            .cloned()
            .collect();
        self.servers.loading = Some(cx.spawn(async move |this, cx| {
            // Directory checks must not hold up known servers on another login.
            let updates = CLIENT.spawn(async move {
                stream::iter(gateways)
                    .map(|(login, remember)| async move {
                        login
                            .refreshed()
                            .await
                            .ok()
                            .flatten()
                            .map(|a| (a, remember))
                    })
                    .buffer_unordered(4)
                    .filter_map(std::future::ready)
                    .collect::<Vec<_>>()
                    .await
            });

            let mut results = stream::iter(servers)
                .map(|server| async move {
                    let source = server.clone();
                    let result = if server.available() {
                        CLIENT
                            .spawn(async move { source.catalogue().await })
                            .await
                            .map_err(|_| "Couldn’t refresh sessions.".to_string())
                            .and_then(|r| r.map_err(|err| err.message))
                    } else {
                        Ok(Catalogue::default())
                    };
                    (server, result)
                })
                .buffer_unordered(4);
            while let Some((server, result)) = results.next().await {
                if this
                    .update(cx, |s, cx| {
                        let part = result.unwrap_or_else(|reason| Catalogue {
                            errors: vec![format!("{} · {reason}", server.name())],
                            ..Default::default()
                        });
                        if check && s.page == Page::Sessions && s.notice.is_none() {
                            s.notice = part.errors.first().cloned();
                        }
                        s.replace_server(server, part, revision);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let updates = updates.await.unwrap_or_default();
            let _ = this.update(cx, |s, cx| {
                s.servers.loading = None;
                if s.page == Page::Sessions && s.job.is_none() && !s.storing && !updates.is_empty()
                {
                    for (account, remember) in updates {
                        if let Some(slot) = s
                            .logins
                            .0
                            .iter_mut()
                            .find(|(a, _)| a.same_account(&account))
                        {
                            *slot = (account, remember);
                        }
                    }
                    s.drafts
                        .retain(|key, _| s.logins.0.iter().any(|(a, _)| a.owns_key(key)));
                    s.enter_account(cx);
                    s.persist_logins(cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn replace_server(&mut self, server: Arc<Account>, part: Catalogue, revision: u64) {
        if self
            .account
            .as_ref()
            .is_some_and(|a| a.same_workspace(&server))
        {
            self.catalogue.targets.clone_from(&part.targets);
        }
        let machines = &mut self.servers.machines;
        if let Some((_, targets)) = machines.iter_mut().find(|(a, _)| a.same_workspace(&server)) {
            *targets = part.targets;
        }
        self.catalogue
            .sessions
            .retain(|v| !server.owns_session(&v.session));
        self.catalogue.sessions.extend(part.sessions);
        self.catalogue
            .sessions
            .sort_by(outpost_client::catalogue::newest_first);
        self.alerts
            .activity
            .snapshot(revision, part.activity, |key| {
                outpost_client::auth::saved_session(key).is_some_and(|s| server.owns_session(&s))
            });
    }
}

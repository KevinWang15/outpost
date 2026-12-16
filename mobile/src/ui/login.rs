//! One active server for management, with sessions from all signed-in servers. Unremembered logins
//! stay in memory. The platform receives a single atomic secure-store update.
use super::{controls::*, *};

#[derive(Default)]
pub(super) struct Logins(pub(super) Vec<(Arc<Account>, bool)>);
impl Logins {
    pub(super) fn select(&mut self, account: Arc<Account>, remember: bool) {
        self.remove(&account);
        self.0.insert(0, (account, remember));
    }
    pub(super) fn servers(&self) -> impl Iterator<Item = Arc<Account>> + '_ {
        self.0.iter().flat_map(|(account, _)| account.workspaces())
    }
    pub(super) fn remembered(&self, account: &Account) -> bool {
        self.0
            .iter()
            .any(|(a, keep)| *keep && a.same_account(account))
    }
    pub(super) fn remembers(&self, key: &str) -> bool {
        self.0
            .iter()
            .any(|(a, keep)| *keep && a.valid() && a.owns_key(key))
    }
    fn remove(&mut self, account: &Account) {
        self.0.retain(|(a, _)| !a.same_account(account));
    }
    pub(super) fn record(&self) -> Option<serde_json::Value> {
        let mut saved = self
            .0
            .iter()
            .filter(|(a, keep)| *keep && a.valid())
            .map(|(a, _)| a.record());
        let mut active = saved.next()?;
        active["others"] = saved.collect::<Vec<_>>().into();
        Some(active)
    }
    fn restore(data: &str) -> Self {
        let mut records = Self::default();
        let Ok(mut active) = serde_json::from_str::<serde_json::Value>(data) else {
            return records;
        };
        if let Some(serde_json::Value::Array(others)) =
            active.get_mut("others").map(serde_json::Value::take)
        {
            for a in others.into_iter().rev().filter_map(Account::from_record) {
                records.select(a, true);
            }
        }
        if let Some(a) = Account::from_record(active) {
            records.select(a, true);
        }
        records
    }
}

impl Phone {
    fn store(&self, op: LoginOperation, cx: &mut App) -> LoginTask {
        self.platform
            .and_then(|p| p.login_store)
            .map_or_else(|| Task::ready(Ok(None)), |start| start(op, cx))
    }

    pub(super) fn enter_account(&mut self, cx: &mut Context<Self>) {
        self.job = None;
        self.signing_in = None;
        self.notice = None;
        let preferences = self.alerts.activity.preferences;
        self.alerts = Default::default();
        self.alerts.activity.preferences = preferences;
        self.catalogue = Catalogue::default();
        self.servers = self.logins.servers().collect();
        self.chat = Default::default();
        self.history = Default::default();
        self.catalogue_list.reset(cx);
        self.switcher.reset(cx);
        self.account = self.logins.0.first().map(|(a, _)| a.clone());
        self.remember = self.logins.0.first().is_some_and(|(_, keep)| *keep);
        self.page = if let Some(account) = &self.account {
            self.address.update(cx, |field, cx| {
                field.set_value_silent(account.server().to_owned(), cx)
            });
            Page::Sessions
        } else {
            Page::Welcome
        };
        self.watch_activity(cx);
        cx.notify();
    }
    pub(super) fn restore_login(&mut self, cx: &mut Context<Self>) {
        let read = self.store(LoginOperation::Read, cx);
        self.storing = true;
        cx.spawn(async move |this, cx| {
            let value = read.await;
            let _ = this.update(cx, |s, cx| {
                s.storing = false;
                match value {
                    Ok(Some(data)) => {
                        s.logins = Logins::restore(&data);
                        s.restore_recent(&data);
                        s.enter_account(cx);
                        if s.account.is_none() {
                            s.persist_logins(cx);
                            s.notice = Some("Sign-in expired. Connect again.".into());
                        }
                    }
                    Ok(None) => {}
                    Err(()) => {
                        s.notice = Some(
                            "Couldn’t read saved logins. Unlock your phone or sign in again."
                                .into(),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn persist_logins(&mut self, cx: &mut Context<Self>) {
        self.recent.save_timer = None;
        if self.storing {
            self.recent.pending = true;
            return;
        }
        let saved = self.store(self.saved_state(cx), cx);
        self.storing = true;
        cx.spawn(async move |this, cx| {
            let result = saved.await;
            let _ = this.update(cx, |s, cx| {
                s.storing = false;
                if std::mem::take(&mut s.recent.pending) {
                    s.persist_logins(cx);
                }
                if result.is_err() {
                    s.notice = Some("Couldn’t update saved accounts. Check device storage.".into());
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn save_login(&mut self, account: Arc<Account>, cx: &mut Context<Self>) {
        if self.storing {
            return;
        }
        self.logins.select(account, self.remember);
        self.enter_account(cx);
        self.persist_logins(cx);
    }
    fn logout(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.storing {
            return;
        }
        self.dismiss_keyboard(w, cx);
        let Some(account) = self.account.take() else {
            return;
        };
        self.logins.remove(&account);
        self.drafts.retain(|key, _| !account.owns_key(key));
        self.recent.forget(&account);
        self.draft = Self::new_editor(true, cx);
        self.enter_account(cx);
        self.persist_logins(cx);
        let revoke = connection::CLIENT.spawn(async move { account.logout().await });
        cx.spawn(async move |this, cx| {
            if !matches!(revoke.await, Ok(Ok(()))) {
                let _ = this.update(cx, |s, cx| {
                    if s.page == Page::Welcome && s.notice.is_none() && s.signing_in.is_none() {
                        s.notice =
                            Some("Signed out here. Couldn’t revoke access on the server.".into());
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
    pub(super) fn cancel_add_account(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.storing {
            return;
        }
        self.dismiss_keyboard(w, cx);
        self.job = None;
        self.signing_in = None;
        self.notice = None;
        self.page = Page::Accounts;
        self.remember = self.logins.0.first().is_some_and(|(_, keep)| *keep);
        cx.notify();
    }
    pub(super) fn accounts_view(&self, cx: &mut Context<Self>) -> Div {
        let mut list = mobile::grouped_list()
            .title("Accounts")
            .footer("Sessions and alerts include all signed-in servers. Select a server for new sessions, Chat and History Search.");
        let servers = self.logins.0.iter().flat_map(|(account, remember)| {
            account
                .workspaces()
                .into_iter()
                .map(move |a| (a, *remember))
        });
        for (i, (a, remember)) in servers.enumerate() {
            let selected = self.account.as_ref().is_some_and(|v| v.same_workspace(&a));
            list = list.child(
                div()
                    .id(("account", i))
                    .aria_label(a.name().to_owned())
                    .aria_selected(selected)
                    .active(|d| d.bg(rgb(BORDER)))
                    .child(
                        mobile::grouped_row(a.name().to_owned())
                            .icon(LucideIcon::Server)
                            .description(a.subtitle())
                            .when(selected, |r| {
                                r.accessory(
                                    lucide_icon(LucideIcon::Check)
                                        .size(px(18.))
                                        .color(rgb(TEXT)),
                                )
                            }),
                    )
                    .when(!self.storing, |d| {
                        d.on_click(cx.listener(move |s, _, w, cx| {
                            if selected {
                                s.navigate_back(w, cx)
                            } else {
                                s.remember = remember;
                                s.save_login(a.clone(), cx)
                            }
                        }))
                    }),
            );
        }
        let body = div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .pt(px(20.))
            .child(
                list.child(row("add-account", LucideIcon::Plus, "Add account").when(
                    !self.storing,
                    |d| {
                        d.on_click(cx.listener(|s, _, _, cx| {
                            s.remember = false;
                            s.address.update(cx, |a, cx| a.set_value_silent("", cx));
                            s.page = Page::Welcome;
                            s.notice = None;
                            cx.notify();
                        }))
                    },
                )),
            )
            .child(
                mobile::grouped_list()
                    .title("Remote machines")
                    .child(
                        row("health", LucideIcon::Activity, "Server status")
                            .child(chevron())
                            .on_click(cx.listener(|s, _, _, cx| s.load_health(None, false, cx))),
                    )
                    .when(!self.catalogue.targets.is_empty(), |d| {
                        d.child(
                            row("profiles", LucideIcon::Network, "Providers and proxies")
                                .child(chevron())
                                .on_click(cx.listener(|s, _, _, cx| s.manage_profiles(cx))),
                        )
                    }),
            )
            .child(
                mobile::grouped_list()
                    .title("On this device")
                    .child(
                        row(
                            "preferences",
                            LucideIcon::SquareTerminal,
                            "Terminal preferences",
                        )
                        .child(chevron())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.page = Page::Preferences;
                            cx.notify();
                        })),
                    )
                    .child(
                        row("alerts", LucideIcon::Bell, "Notifications")
                            .child(chevron())
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.page = Page::Alerts {
                                    from_accounts: true,
                                };
                                cx.notify();
                            })),
                    ),
            )
            .child(
                mobile::grouped_list().child(
                    row(
                        "logout",
                        LucideIcon::LogOut,
                        if self.account.as_ref().is_some_and(|a| a.is_gateway()) {
                            "Sign out of Gateway"
                        } else {
                            "Sign out of current account"
                        },
                    )
                    .when(!self.storing, |d| {
                        d.on_click(cx.listener(|s, _, w, cx| s.logout(w, cx)))
                    }),
                ),
            );
        self.panel("Accounts and settings", cx)
            .child(scroll("accounts-view", body))
    }
}

#[cfg(test)]
mod tests {
    use super::{Account, Arc, Logins};
    fn account(origin: &str, id: &str) -> Arc<Account> {
        let record = serde_json::json!({
            "origin": origin,
            "credential": {
                "account": {"id": id, "name": id, "email": null},
                "token": format!("op_app_{}", outpost_client::auth::random_proof()),
                "expiresAt": 4102444800000_i64
            }
        });
        Account::restore(&record.to_string()).unwrap()
    }
    #[test]
    fn server_selection_survives_restart_with_one_saved_gateway_credential() {
        outpost_client::api::install_tls();
        let mut record = account("https://gw.example", "one").record();
        record["credential"]["gateway"] = serde_json::json!({
            "servers": (["Offline", "Studio", "Work"]).map(|name| serde_json::json!({
                "id": outpost_client::auth::random_uuid(), "name": name, "online": name != "Offline",
                "revision": outpost_client::auth::random_uuid(), "acknowledged": true
            }))
        });
        let first = Account::from_record(record).unwrap();
        assert_eq!(first.name(), "Studio");
        let work = first.workspaces().pop().unwrap();
        let mut logins = Logins::default();
        logins.select(first.clone(), true);
        logins.select(work.clone(), true);
        let data = logins.record().unwrap().to_string();
        assert_eq!(data.matches("op_app_").count(), 1);
        let mut restored = Logins::restore(&data);
        assert_eq!(restored.0[0].0.name(), "Work");
        assert!(restored.0[0].0.same_workspace(&work));
        assert!(!restored.0[0].0.same_workspace(&first));
        assert_eq!(restored.0[0].0.workspaces().len(), 3);
        restored.remove(&first);
        assert!(restored.record().is_none());
    }

    #[test]
    fn secrets_only_persist_by_opt_in_and_sign_out_is_scoped() {
        outpost_client::api::install_tls();
        let a = account("https://a.example", "one");
        let b = account("https://b.example", "one");
        let c = account("https://a.example", "temporary");
        let mut list = Logins::default();
        list.select(a.clone(), true);
        list.select(b.clone(), true);
        list.select(c.clone(), false);
        let data = list.record().unwrap().to_string();
        assert!(!data.contains("temporary"));
        let mut list = Logins::restore(&data);
        assert_eq!(list.0.len(), 2);
        assert!(list.0[0].0.same_account(&b));
        list.select(a.clone(), true);
        assert_eq!(list.0.len(), 2);
        list.remove(&a);
        assert!(list.0[0].0.same_account(&b));
        let key = serde_json::json!(["https://a.example", "one", "box", "session"]).to_string();
        assert!(a.owns_key(&key) && !b.owns_key(&key) && !c.owns_key(&key));
        list.remove(&b);
        assert!(list.record().is_none());
    }
}

//! Keep sign-in and sign-out ordered with respect to platform storage.
//! Never restore a saved session after a newer navigation or sign-out.
use super::*;

impl Phone {
    fn store(&self, op: LoginOperation, cx: &mut App) -> LoginTask {
        self.platform
            .and_then(|p| p.login_store)
            .map_or_else(|| Task::ready(Ok(None)), |start| start(op, cx))
    }

    fn enter_account(&mut self, account: Arc<Account>, cx: &mut Context<Self>) {
        self.address.update(cx, |field, cx| {
            field.set_value_silent(account.server().to_owned(), cx)
        });
        self.account = Some(account);
        self.page = Page::Sessions;
        self.refresh(cx);
    }

    pub(super) fn restore_login(&mut self, cx: &mut Context<Self>) {
        let read = self.store(LoginOperation::Read, cx);
        self.storing = true;
        cx.spawn(async move |this, cx| {
            let value = read.await;
            let _ =
                this.update(cx, |s, cx| {
                    s.storing = false;
                    match value {
                        Ok(Some(data)) => {
                            if let Some(account) = Account::restore(&data) {
                                s.remember = true;
                                s.enter_account(account, cx);
                            } else {
                                s.forget_login(None, cx);
                                s.notice = Some("Sign-in expired. Connect again.".into());
                            }
                        }
                        Ok(None) => {}
                        Err(()) => s.notice = Some(
                            "Couldn’t read the saved login. Unlock your phone or sign in again."
                                .into(),
                        ),
                    }
                    cx.notify();
                });
        })
        .detach();
    }

    pub(super) fn save_login(&mut self, account: Arc<Account>, cx: &mut Context<Self>) {
        let op = if self.remember {
            LoginOperation::Write(account.encoded())
        } else {
            LoginOperation::Clear
        };
        let saved = self.store(op, cx);
        self.storing = true;
        cx.spawn(async move |this, cx| {
            let result = saved.await;
            let _ = this.update(cx, |s, cx| {
                s.storing = false;
                s.enter_account(account, cx);
                if result.is_err() {
                    s.notice = Some(
                        if s.remember {
                            "Couldn’t save this login. Sign in again next time."
                        } else {
                            "Couldn’t remove the previous saved login."
                        }
                        .into(),
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn forget_login(&mut self, account: Option<Arc<Account>>, cx: &mut Context<Self>) {
        self.remember = false;
        self.storing = true;
        let cleared = self.store(LoginOperation::Clear, cx);
        // Remove local access even if the server can't be reached to revoke the token.
        let revoke = account
            .map(|account| super::connection::CLIENT.spawn(async move { account.logout().await }));
        cx.spawn(async move |this, cx| {
            let deleted = cleared.await.is_ok();
            let _ = this.update(cx, |s, cx| {
                s.storing = false;
                if !deleted {
                    s.notice =
                        Some("Couldn’t delete the saved login. Check device storage.".into());
                }
                cx.notify();
            });
            if let Some(revoke) = revoke
                && !matches!(revoke.await, Ok(Ok(())))
            {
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
}

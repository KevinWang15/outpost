//! Read the server's cached status on demand. Only an explicit refresh asks
//! the remote machines to inspect stale software reports.
use super::{controls::*, *};
use futures_util::{StreamExt, stream};
use outpost_client::{
    api::Call,
    auth::parse,
    creation::target_path,
    health::{ServerHealth, TargetSoftware},
};
use reqwest::Method;

impl Phone {
    pub(super) fn load_health(
        &mut self,
        action: Option<Call>,
        inspect: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.account.clone() else {
            return;
        };
        if self.job.is_some() {
            return;
        }
        self.page = Page::Health;
        self.run(
            async move {
                if let Some(call) = action {
                    account.request(call).await?;
                }
                let mut health: ServerHealth = parse(
                    account.request(Call::get("/status")).await?,
                    "Invalid server status.",
                )?;
                if inspect {
                    let stale = health
                        .machines
                        .iter_mut()
                        .filter(|m| m.connected && (m.software_stale || m.software.is_none()));
                    stream::iter(stale)
                        .for_each_concurrent(3, |machine| {
                            let account = &account;
                            async move {
                                let Ok(path) = target_path(&machine.id) else {
                                    return;
                                };
                                let result = account
                                    .request(Call::get(format!("{path}/software")))
                                    .await
                                    .and_then(|v| {
                                        parse::<TargetSoftware>(v, "Invalid software status.")
                                    });
                                match result {
                                    Ok(report) => {
                                        machine.software = Some(report.software);
                                        machine.software_stale = false;
                                        machine.installations = report.installations;
                                    }
                                    Err(error) => machine.session_error = Some(error.message),
                                }
                            }
                        })
                        .await;
                }
                Ok(health)
            },
            |s, health, _| s.health = Some(health),
            cx,
        );
    }

    pub(super) fn close_health(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_keyboard(w, cx);
        self.health = None;
        self.job = None;
        self.notice = None;
        self.page = Page::Accounts;
        cx.notify();
    }
    pub(super) fn health_view(&self, cx: &mut Context<Self>) -> Div {
        let account = self.account.as_ref().expect("active login");
        let busy = self.job.is_some();
        let mut view = div().child(section(account.server().to_owned())).child(
            mobile::grouped_list().child(
                row(
                    "inspect",
                    LucideIcon::RefreshCw,
                    if busy {
                        "Checking…"
                    } else {
                        "Refresh machine status"
                    },
                )
                .when(!busy, |d| {
                    d.on_click(cx.listener(|s, _, _, cx| s.load_health(None, true, cx)))
                }),
            ),
        );
        if let Some(health) = &self.health {
            for (i, n) in health.notices(account.server()).into_iter().enumerate() {
                let mut notice = mobile::grouped_list().child(
                    div()
                        .p(px(14.))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(n.title))
                        .child(hint(n.summary))
                        .when_some(n.detail, |d, detail| d.child(hint(detail))),
                );
                let mut actions = Vec::new();
                match n.kind.as_str() {
                    "history-embedding" => {
                        actions.push(("Retry indexing", Call::post("/history/retry")));
                        if n.can_use_mirror {
                            actions.push((
                                "Use hf-mirror.com",
                                Call::new(Method::PUT, "/history/config")
                                    .json(serde_json::json!({"source":"hf-mirror"})),
                            ));
                        }
                    }
                    "history-machine" => {
                        actions.push(("Refresh history", Call::post("/history/refresh")))
                    }
                    _ if n.can_dismiss_installs => {
                        if let Some(id) = n.target_id
                            && let Ok(path) = target_path(&id)
                        {
                            actions.push((
                                "Dismiss failed installs",
                                Call::new(Method::DELETE, format!("{path}/installations")),
                            ));
                        }
                    }
                    _ => {}
                }
                for (name, call) in actions {
                    notice = notice.child(row((name, i), LucideIcon::ArrowRight, name).when(
                        !busy,
                        |d| {
                            d.on_click(cx.listener(move |s, _, _, cx| {
                                s.load_health(Some(call.clone()), false, cx)
                            }))
                        },
                    ));
                }
                view = view.child(div().mt(px(14.)).child(notice));
            }
            view = view.child(section("Remote machines"));
            let mut machines = mobile::grouped_list();
            for m in &health.machines {
                let status = if !m.connected {
                    "Offline".to_owned()
                } else if let Some(software) = &m.software {
                    format!(
                        "{} of {} tools installed",
                        software.installed_tools, software.total_tools
                    )
                } else {
                    "Refresh to check software".into()
                };
                machines =
                    machines.child(div().p(px(14.)).child(m.name.clone()).child(hint(status)));
            }
            view = view.child(machines);
        }
        self.panel("Server status", Self::close_health, cx)
            .child(scroll("health", view))
    }
}

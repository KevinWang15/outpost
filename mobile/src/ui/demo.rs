use super::*;
use serde_json::json;

pub(super) fn catalogue(w: &mut Window, cx: &mut Context<Phone>) -> Phone {
    let (tx, events) = async_channel::unbounded();
    let recognize = move |id, command| {
        let result = match command {
            SpeechCommand::Start(_) => {
                tx.try_send((id, SpeechEvent::Listening)).unwrap();
                SpeechEvent::Partial(
                    "Check the changes and summarize the results in Chinese".into(),
                )
            }
            SpeechCommand::Cancel => SpeechEvent::Final("Late result".into()),
            SpeechCommand::Finish => SpeechEvent::Final("。请检查".into()),
        };
        tx.try_send((id, result)).unwrap();
    };
    let mut phone = Phone::empty(w, cx).with_dictation(recognize, events, w, cx);
    phone.page = Page::Sessions;
    let origin = crate::sample::ORIGIN;
    phone.account = Account::restore(
        &json!({"origin":origin,"credential":{
            "account":{"id":"demo","name":"Workspace","email":null},
            "token":format!("op_app_{}",outpost_client::auth::random_proof()),
            "expiresAt":4102444800000_i64
        }})
        .to_string(),
    );
    phone.logins.select(phone.account.clone().unwrap(), true);
    phone.catalogue = crate::sample::sessions();
    phone.servers.machines.push((
        phone.account.clone().unwrap(),
        phone.catalogue.targets.clone(),
    ));
    phone.alerts.activity.statuses = std::mem::take(&mut phone.catalogue.activity);
    phone
}

/// Browser entry points are starting states of the normal phone UI.
#[cfg(target_family = "wasm")]
impl Phone {
    pub fn browser_live(
        server: &str,
        events: async_channel::Receiver<PlatformEvent>,
        platform: PlatformHooks,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let phone = Self::start(events, platform, w, cx);
        phone
            .address
            .update(cx, |field, cx| field.set_value_silent(server, cx));
        phone
    }

    pub fn browser_preview(scene: &str, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut phone = catalogue(w, cx);
        match scene {
            "welcome" => return Self::empty(w, cx),
            "preferences" => phone.page = Page::Preferences,
            "accounts" => phone.page = Page::Accounts,
            "new" => phone.begin_creation(w, cx),
            "terminal" | "keyboard" | "compose" | "search" | "files" | "todo" => {
                phone.open(phone.catalogue.sessions[0].clone(), w, cx);
                let tool = match scene {
                    "keyboard" => Tool::Keys,
                    "compose" => Tool::Compose,
                    "search" => Tool::Find,
                    _ => Tool::None,
                };
                phone.set_tool(tool, w, cx);
                if scene == "files" {
                    phone.open_files(cx);
                } else if scene == "todo" {
                    phone.todo = Some(todo::Notes::new(crate::sample::notes(), cx));
                    phone.page = Page::Todo;
                }
            }
            "wide" => {
                phone.example = Example::Desktop;
                phone.preview(w, cx);
            }
            _ => {}
        }
        phone
    }
}

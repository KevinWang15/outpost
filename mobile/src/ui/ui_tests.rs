//! Offline interaction tests for the actual phone list, settings and banner.
use super::*;
use crate::activity::Alert;
use outpost_client::{activity::Status, auth::ListedSession};
use outpost_protocol::activity::{ActivityState::*, BlockedKind::*};
use serde_json::json;

fn test_platform() -> PlatformHooks {
    PlatformHooks {
        login_store: Some(|_, _| Task::ready(Ok(None))),
        open: |_, _| false,
        dismiss: || {},
        settings: |_| 0,
        chime: || {},
        show_keyboard: Window::request_virtual_keyboard,
        storage: || None,
        document: Some(|_, _, _| Task::ready(Ok(None))),
    }
}

fn catalogue(w: &mut Window, cx: &mut Context<Phone>) -> Phone {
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
    let origin = "https://terminal.example";
    phone.account = Account::restore(
        &json!({"origin":origin,"credential":{
            "account":{"id":"demo","name":"Workspace","email":null},
            "token":format!("op_app_{}",outpost_client::auth::random_proof()),
            "expiresAt":4102444800000_i64
        }})
        .to_string(),
    );
    phone.logins.select(phone.account.clone().unwrap(), true);
    phone
        .catalogue
        .targets
        .push(outpost_client::catalogue::Target {
            id: "box-0".into(),
            name: "Studio".into(),
        });
    let rows = [
        ("Release checks", "codex", "Studio", Working, None, Some(68)),
        (
            "Refactor API client",
            "claude",
            "Studio",
            Waiting,
            Some(Permission),
            None,
        ),
        (
            "iOS keyboard",
            "codex",
            "MacBook Pro",
            Waiting,
            Some(Question),
            None,
        ),
        ("Search indexing", "claude", "Linux", Finished, None, None),
        ("Build pipeline", "codex", "Linux", Error, None, None),
        ("Update docs", "codex", "Studio", Idle, None, None),
    ];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64;
    for (i, (title, tool, machine, state, blocked_kind, progress)) in rows.into_iter().enumerate() {
        let choice = ListedSession {
            session_id: format!("session-{i}"),
            target_id: format!("box-{i}"),
            title: format!("{title} · {machine}"),
            tool: tool.into(),
            detail: String::new(),
            last_used_at: Some(now - [0., 60., 180., 720., 1860., 7200.][i] * 1000.),
            last_activity_at: None,
            pending_prompts: if i == 0 { 2 } else { 0 },
            activity: None,
        }
        .choice(origin, "demo", machine);
        phone.alerts.activity.statuses.insert(
            choice.id.clone(),
            Status {
                state,
                blocked_kind,
                progress,
            },
        );
        phone.catalogue.sessions.push(choice);
    }
    phone
}

pub fn exercise_alerts(test: &mut HeadlessAppContext) {
    outpost_client::api::install_tls();
    for (width, height) in [(390., 844.), (320., 844.), (750., 320.)] {
        let window = test
            .open_window(size(px(width), px(height)), |w, cx| {
                cx.new(|cx| catalogue(w, cx))
            })
            .unwrap();
        let draw = |test: &mut HeadlessAppContext, name: &str| {
            test.run_until_parked();
            test.update_window(window.into(), |_, w, cx| w.draw(cx).clear(cx))
                .unwrap();
            let frame = test.capture_screenshot(window.into()).unwrap();
            if let Some(path) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
                frame
                    .save(std::path::PathBuf::from(path).join(format!("phone-{width}-{name}.png")))
                    .unwrap();
            }
            frame
        };
        let tap = |test: &mut HeadlessAppContext, x, y| {
            test.update_window(window.into(), |_, w, cx| {
                for phase in [TouchPhase::Started, TouchPhase::Ended] {
                    w.dispatch_event(
                        PlatformInput::Touch(TouchEvent {
                            id: TouchId(1),
                            phase,
                            position: point(px(x), px(y)),
                            ..Default::default()
                        }),
                        cx,
                    );
                }
            })
            .unwrap();
        };
        // Use a connected pane with no network transport. Exercise the same
        // touch targets a terminal session provides on both phone platforms.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                s.preview(w, cx);
                s.page = Page::Terminal;
                let (mut live, _) = Live::new(
                    s.account.clone().unwrap(),
                    connection::CLIENT.handle().clone(),
                );
                live.apply(
                    &mut s.screen,
                    outpost_client::ServiceEvent::Json(json!({"event":"opened","pane":1})),
                );
                live.status = crate::live::Status::Online;
                s.live = Some(live);
            });
        })
        .unwrap();
        draw(test, "keyboard-closed");
        let open_x = if width > height {
            478.
        } else if width < 365. {
            232.
        } else {
            253.
        };
        tap(test, open_x, height - 30.);
        let letters = draw(test, "keyboard");
        let control_x = width * 0.07;
        tap(test, control_x, height - 25.);
        assert!(draw(test, "keyboard-control") != letters);
        tap(
            test,
            width * 0.2,
            height - if width > height { 100. } else { 128. },
        );
        assert!(draw(test, "keyboard-released") == letters);
        let top_row = height - if width > height { 175. } else { 230. };
        // Switching back to the system keyboard cancels a pending Alt.
        tap(test, width * 0.2, height - 25.);
        draw(test, "keyboard-alt");
        tap(test, width - 76., top_row);
        let direct = draw(test, "keyboard-system");
        assert!(direct != letters);
        tap(test, width - 116., height - 30.);
        assert!(draw(test, "keyboard-return") == letters);
        tap(test, width * 0.32, height - 25.);
        let symbols = draw(test, "keyboard-symbols");
        assert!(symbols != letters);
        tap(test, width * 0.77, height - 25.);
        let functions = draw(test, "keyboard-functions");
        assert!(functions != letters && functions != symbols);
        tap(test, width - 27., top_row);
        draw(test, "keyboard-dismissed");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(s.tool == Tool::None);
                s.live = None;
                s.page = Page::Sessions;
                cx.notify();
            });
        })
        .unwrap();
        if width > height {
            let all = draw(test, "sessions");
            tap(test, 225., 155.);
            assert!(draw(test, "needs-you") != all);
            tap(test, 97., height - 35.);
            test.update_window(window.into(), |root, _, cx| {
                let phone = root.downcast::<Phone>().unwrap();
                let state = phone.read(cx);
                assert!(state.alerts.activity.needs_only);
                assert!(state.page == Page::Accounts);
            })
            .unwrap();
            continue;
        }
        let account = test
            .update_window(window.into(), |root, _, cx| {
                root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                    s.page = Page::Welcome;
                    s.platform = Some(test_platform());
                    cx.notify();
                    s.account.take()
                })
            })
            .unwrap();
        let welcome = draw(test, "welcome");
        tap(test, width - 53., 531.);
        let remembered = draw(test, "remember");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(s.remember);
                assert!(welcome != remembered);
                s.platform = None;
                s.account = account;
                s.page = Page::Sessions;
                cx.notify();
            });
        })
        .unwrap();
        let full = draw(test, "sessions");
        test.update_window(window.into(), |root, _, cx| {
            let phone = root.downcast::<Phone>().unwrap();
            phone
                .read(cx)
                .filter
                .clone()
                .update(cx, |f, cx| f.set_value("No matches", cx));
        })
        .unwrap();
        assert!(draw(test, "empty-search") != full);
        tap(test, width / 2., 545.);
        draw(test, "cleared");
        test.update_window(window.into(), |root, _, cx| {
            assert!(
                root.downcast::<Phone>()
                    .unwrap()
                    .read(cx)
                    .filter
                    .read(cx)
                    .value()
                    .is_empty()
            );
        })
        .unwrap();
        tap(test, 95., 806.);
        draw(test, "accounts");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(s.page == Page::Accounts);
                s.page = Page::Preferences;
                cx.notify();
            });
        })
        .unwrap();
        draw(test, "preferences");
        tap(test, 42., 133.);
        draw(test, "preferences-small");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert_eq!(s.preferences.font_size, 8.);
                s.preferences = Default::default();
                s.page = Page::New;
                s.creation = Some(create::example(cx));
                cx.notify();
            });
        })
        .unwrap();
        draw(test, "new-session");
        tap(test, 29., 32.);
        draw(test, "back-list");
        tap(test, width * 0.75, 155.);
        assert!(draw(test, "needs-you") != full);
        test.update_window(window.into(), |root, _, cx| {
            assert!(
                root.downcast::<Phone>()
                    .unwrap()
                    .read(cx)
                    .alerts
                    .activity
                    .needs_only
            );
        })
        .unwrap();
        tap(test, width - 126., 38.);
        draw(test, "alerts");
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(matches!(
                    s.page,
                    Page::Alerts {
                        from_accounts: false
                    }
                ));
                s.preview(w, cx);
                s.page = Page::Terminal;
                s.selected = Some(s.catalogue.sessions[0].clone());
                s.draft
                    .update(cx, |editor, cx| editor.set_value("Keep this draft", cx));
                // Disable networking in this fixture. Tapping still follows normal navigation.
                s.account = None;
            });
        })
        .unwrap();
        draw(test, "terminal");
        tap(test, width - 38., height - 30.);
        let compose = draw(test, "draft");
        let mic = (width - 84., height - 30.);
        tap(test, mic.0, mic.1);
        let listening = draw(test, "listening");
        assert!(listening != compose);
        // The same tap lands in the strip above both one- and two-line drafts.
        tap(test, width - 42., height - 96.);
        draw(test, "cancelled");
        let draft = |test: &mut HeadlessAppContext| {
            test.update_window(window.into(), |root, _, cx| {
                let phone = root.downcast::<Phone>().unwrap();
                let s = phone.read(cx);
                assert!(!s.dictation.busy());
                assert!(s.tool == Tool::Compose);
                s.draft.read(cx).value().to_owned()
            })
            .unwrap()
        };
        assert_eq!(draft(test), "Keep this draft");
        tap(test, mic.0, mic.1);
        draw(test, "dictating");
        tap(test, mic.0, mic.1);
        draw(test, "dictated");
        assert_eq!(draft(test), "Keep this draft。请检查");
        // Closing the editor must cancel the next attempt. The backend
        // deliberately delivers a late result after cancellation.
        tap(test, mic.0, mic.1);
        test.run_until_parked();
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(s.dictation.busy());
                s.set_tool(Tool::None, w, cx);
                assert!(!s.dictation.busy());
                s.draft
                    .update(cx, |editor, cx| editor.set_value("Keep this draft", cx));
            });
        })
        .unwrap();
        draw(test, "closed-draft");
        tap(test, 76., 27.);
        draw(test, "switch");
        test.update_window(window.into(), |root, _, cx| {
            assert!(root.downcast::<Phone>().unwrap().read(cx).page == Page::Switch);
        })
        .unwrap();
        tap(test, 26., 30.);
        draw(test, "after-switch");
        tap(test, width - 32., 30.);
        draw(test, "menu");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(s.page == Page::Menu);
                let notes = outpost_protocol::session::SessionTodo {
                    scratchpad: "Release notes\nCheck the mobile builds before tagging.".into(),
                    prompts: [
                        "Run the integration tests on both platforms.",
                        "Summarize the changes in Chinese.",
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, text)| outpost_protocol::session::SessionTodoPrompt {
                        id: format!("p{i}"),
                        text: text.into(),
                    })
                    .collect(),
                    updated_at: None,
                };
                s.todo = Some(todo::Notes::new(notes, cx));
                s.page = Page::Todo;
                cx.notify();
            });
        })
        .unwrap();
        draw(test, "todo");
        tap(test, 28., 26.);
        draw(test, "return-menu");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(s.page == Page::Menu && s.todo.is_none());
                s.platform = Some(test_platform());
                s.page = Page::Files;
                let data: Vec<_> = [
                    (
                        "build-report.md",
                        "application/octet-stream",
                        "published",
                        3240,
                    ),
                    ("terminal.png", "image/png", "published", 321745),
                    (
                        "release.zip",
                        "application/octet-stream",
                        "received",
                        12300415,
                    ),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (name, mime, source, size))| {
                    json!({
                        "name": name, "mediaType": mime, "source": source, "size": size,
                        "id": format!("{i:032x}"), "createdAt": "2026-12-13T00:00:00Z"
                    })
                })
                .collect();
                s.file_event(&json!({"event":"files","files":data}));
                assert_eq!(s.files.list.as_ref().unwrap().len(), 3);
                cx.notify();
            });
        })
        .unwrap();
        draw(test, "files");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                let file = s.files.list.as_ref().unwrap()[0].clone();
                s.view_file(file.clone(), cx);
                s.preview_ready(
                    file.id,
                    outpost_protocol::files::PreviewKind::Text,
                    "text/plain".into(),
                    b"All builds passed.",
                    cx,
                );
            });
        })
        .unwrap();
        draw(test, "file-view");
        tap(test, 26., 26.);
        draw(test, "back-files");
        tap(test, 26., 26.);
        draw(test, "back-menu");
        tap(test, 26., 26.);
        test.update_window(window.into(), |root, _, cx| {
            let phone = root.downcast::<Phone>().unwrap();
            let s = phone.read(cx);
            assert!(s.page == Page::Terminal);
            assert_eq!(s.draft.read(cx).value(), "Keep this draft");
        })
        .unwrap();
        let before = draw(test, "before-alert");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                let key = s.catalogue.sessions[1].id.clone();
                let status = s.alerts.activity.statuses[&key];
                s.alerts.activity.transition(
                    Alert {
                        key,
                        title: "Refactor API client".into(),
                        machine: "Studio".into(),
                        status,
                        occurrence: None,
                    },
                    1,
                    crate::activity::Presentation::Banner,
                );
                cx.notify();
            });
        })
        .unwrap();
        let after = draw(test, "banner");
        let scale = after.width() as f32 / width;
        assert!(before != after);
        assert!(
            after
                .enumerate_pixels()
                .all(|(x, y, p)| y as f32 / scale < 62. || before.get_pixel(x, y) == p),
            "a banner must not move the terminal"
        );
        tap(test, 135., 38.);
        test.update_window(window.into(), |root, _, cx| {
            let phone = root.downcast::<Phone>().unwrap();
            let s = phone.read(cx);
            assert_eq!(s.selected.as_ref().unwrap().id, s.catalogue.sessions[1].id);
            assert_eq!(s.drafts[&s.catalogue.sessions[0].id].0, "Keep this draft");
            assert!(s.alerts.activity.current().is_none());
        })
        .unwrap();
    }
}

//! Offline interaction tests for the actual phone list, settings and banner.
use super::demo::catalogue;
use super::*;
use crate::activity::Alert;
use serde_json::json;

fn test_platform() -> PlatformHooks {
    PlatformHooks {
        notifications: None,
        login_store: Some(|_, _| Task::ready(Ok(None))),
        open: |_, _| false,
        preview_html: None,
        dismiss: || {},
        settings: |_| 0,
        chime: || {},
        show_keyboard: Window::request_virtual_keyboard,
        storage: || None,
        document: Some(|_, _, _| Task::ready(Ok(None))),
    }
}

pub fn exercise_alerts(test: &mut HeadlessAppContext) {
    outpost_client::api::install_tls();
    for (width, height) in [(390., 844.), (320., 844.), (750., 320.)] {
        let window = test
            .open_window(size(px(width), px(height)), |w, cx| {
                cx.new(|cx| catalogue(w, cx))
            })
            .unwrap();
        // A remembered login owns the saved draft. A temporary session or a
        // stale key in storage must never leak into a different account.
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                let key = s.catalogue.sessions[0].id.clone();
                s.recent.visit(&key);
                s.drafts
                    .insert(key.clone(), ("unsubmitted 你好".into(), true));
                s.drafts
                    .insert("unrelated".into(), ("discard".into(), false));
                let LoginOperation::Write(data) = s.saved_state(cx) else {
                    panic!()
                };
                assert!(!data.contains("discard"));
                s.recent = Default::default();
                s.drafts.clear();
                s.restore_recent(&data);
                assert_eq!(s.recent.keys, std::slice::from_ref(&key));
                assert_eq!(s.drafts[&key], ("unsubmitted 你好".into(), true));
                s.recent = Default::default();
                s.drafts.clear();
            });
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
        let insets = |test: &mut HeadlessAppContext, top: f32, bottom: f32, keyboard| {
            test.update_window(window.into(), |root, _, cx| {
                root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                    s.surface_insets = Some((
                        Edges {
                            top: px(top),
                            bottom: px(bottom),
                            ..Default::default()
                        },
                        keyboard,
                    ));
                    cx.notify();
                });
            })
            .unwrap();
        };
        let touch = |test: &mut HeadlessAppContext, phase, x, y| {
            test.update_window(window.into(), |_, w, cx| {
                w.dispatch_event(
                    PlatformInput::Touch(TouchEvent {
                        id: TouchId(1),
                        phase,
                        position: point(px(x), px(y)),
                        ..Default::default()
                    }),
                    cx,
                );
            })
            .unwrap();
        };
        let tap = |test: &mut HeadlessAppContext, x, y| {
            touch(test, TouchPhase::Started, x, y);
            touch(test, TouchPhase::Ended, x, y);
        };
        let swipe = |test: &mut HeadlessAppContext, from, to, y| {
            touch(test, TouchPhase::Started, from, y);
            touch(test, TouchPhase::Moved, to, y);
            touch(test, TouchPhase::Ended, to, y);
            test.advance_clock(Duration::from_millis(350));
        };
        let assert_page = |test: &mut HeadlessAppContext, expected| {
            test.update_window(window.into(), |root, _, cx| {
                assert_eq!(root.downcast::<Phone>().unwrap().read(cx).page, expected);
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
        if width == 390. {
            // The account bar fills the home-indicator inset. Its controls
            // stay above it, and a software keyboard reserves its own space.
            insets(test, 62., 34., false);
            let safe = draw(test, "sessions-safe-area");
            let scale = safe.width() as f32 / width;
            let footer = safe.get_pixel(4, ((height - 55.) * scale) as u32);
            assert_eq!(safe.get_pixel(4, safe.height() - 1), footer);
            assert_ne!(safe.get_pixel(4, ((height - 102.) * scale) as u32), footer);
            // The focused search field should still surround the touch point.
            let filter = test
                .update_window(window.into(), |root, _, cx| {
                    root.downcast::<Phone>()
                        .unwrap()
                        .read(cx)
                        .catalogue_list
                        .filter
                        .clone()
                })
                .unwrap();
            test.update(|cx| filter.update(cx, |f, cx| f.set_value("yes", cx)));
            draw(test, "sessions-search");
            touch(test, TouchPhase::Started, 75., 160.);
            test.advance_clock(Duration::from_millis(700));
            touch(test, TouchPhase::Ended, 75., 160.);
            insets(test, 62., 300., true);
            let search = draw(test, "sessions-keyboard");
            let field_y = (160. * scale) as u32;
            let field_edge = (18. * scale) as u32;
            assert!(search.get_pixel(field_edge, field_y)[0] > 110);
            assert_eq!(
                search.get_pixel(4, search.height() - 1),
                safe.get_pixel(4, 1)
            );
            // Drag the first handle down past the filters and one letter right.
            touch(test, TouchPhase::Started, 63., 144.);
            touch(test, TouchPhase::Moved, 71., 240.);
            draw(test, "sessions-loupe");
            touch(test, TouchPhase::Ended, 71., 240.);
            test.update(|cx| {
                assert_eq!(filter.read(cx).selected_range(), 1..3);
                filter.update(cx, |f, cx| f.clear(cx));
            });
            test.update_window(window.into(), |root, w, cx| {
                root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                    s.dismiss_keyboard(w, cx);
                    s.surface_insets = None;
                    cx.notify();
                });
            })
            .unwrap();
            draw(test, "sessions-restored");
            // A refresh can reorder the catalogue while Compose is revealed.
            // The action must follow the original row and a swipe must not attach.
            swipe(test, 300., 154., 235.);
            let actions = |test: &mut HeadlessAppContext, name| {
                let frame = draw(test, name);
                let scale = frame.width() as f32 / width;
                [235., 315.].map(|y| {
                    frame.get_pixel(((width - 8.) * scale) as u32, (y * scale) as u32)[0] > 200
                })
            };
            assert_eq!(actions(test, "compose-action"), [true, false]);
            let swap = |test: &mut HeadlessAppContext| {
                test.update_window(window.into(), |root, _, cx| {
                    root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                        assert!(s.page == Page::Sessions && s.live.is_none());
                        s.catalogue.sessions.swap(0, 1);
                        cx.notify();
                    });
                })
                .unwrap();
            };
            swap(test);
            assert_eq!(actions(test, "compose-reordered"), [false, true]);
            tap(test, 150., 315.);
            swap(test);
            test.advance_clock(Duration::from_millis(350));
            draw(test, "compose-dismissed");
        }
        test.update_window(window.into(), |root, _, cx| {
            let phone = root.downcast::<Phone>().unwrap();
            phone
                .read(cx)
                .catalogue_list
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
                    .catalogue_list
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
        let prefs = draw(test, "preferences");
        swipe(test, width / 3., width - 4., 200.);
        assert_page(test, Page::Preferences);
        touch(test, TouchPhase::Started, 6., 200.);
        touch(test, TouchPhase::Moved, width * 0.6, 200.);
        assert!(draw(test, "back-drag") != prefs);
        touch(test, TouchPhase::Cancelled, width * 0.6, 200.);
        test.advance_clock(Duration::from_millis(350));
        assert!(draw(test, "cancel-back") == prefs);
        tap(test, 42., 133.);
        draw(test, "preferences-updated");
        swipe(test, 6., width - 16., 200.);
        assert_page(test, Page::Accounts);
        draw(test, "settings-parent");
        swipe(test, 6., width - 16., 292.);
        assert_page(test, Page::Sessions);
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
        if width == 390. {
            // Android can resize the surface for the keyboard, or cover just
            // the navigation bar. Only the former should replace Submit.
            let submit_visible = |test: &mut HeadlessAppContext, bottom: f32, visible, name| {
                insets(test, 0., bottom, visible);
                let frame = draw(test, name);
                let scale = frame.width() as f32 / width;
                frame.get_pixel(
                    (60. * scale) as u32,
                    ((height - bottom - 37.) * scale) as u32,
                )[0] > 200
            };
            assert!(!submit_visible(test, 0., true, "resized-ime"));
            assert!(submit_visible(test, 32., false, "system-bar"));
            test.update_window(window.into(), |root, _, cx| {
                root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                    s.surface_insets = None;
                    cx.notify();
                });
            })
            .unwrap();
            tap(test, 132., 132.);
            draw(test, "open-machine");
            test.advance_clock(Duration::from_millis(350));
            draw(test, "machines");
            swipe(test, 6., 264., 220.);
            draw(test, "machine-back");
            test.update_window(window.into(), |root, _, cx| {
                let phone = root.downcast::<Phone>().unwrap();
                let s = phone.read(cx);
                assert!(s.page == Page::New && s.creation.is_some());
            })
            .unwrap();
        }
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
        tap(test, 108., 136.);
        draw(test, "alerts-muted");
        tap(test, 108., 293.);
        test.update_window(window.into(), |root, _, cx| {
            let phone = root.downcast::<Phone>().unwrap();
            let prefs = phone.read(cx).alerts.activity.preferences;
            assert!(prefs.muted && !prefs.completions);
        })
        .unwrap();
        tap(test, width - 54., 136.);
        draw(test, "alerts-enabled");
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(!s.alerts.activity.preferences.muted);
                assert!(matches!(
                    s.page,
                    Page::Alerts {
                        from_accounts: false
                    }
                ));
                s.preview(w, cx);
                s.page = Page::Terminal;
                s.selected = Some(s.catalogue.sessions[0].clone());
                s.catalogue_list
                    .filter
                    .update(cx, |f, cx| f.set_value("Studio", cx));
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
        assert_page(test, Page::Switch);
        test.update_window(window.into(), |root, _, cx| {
            let phone = root.downcast::<Phone>().unwrap();
            let s = phone.read(cx);
            assert!(s.switcher.filter.read(cx).value().is_empty());
            s.switcher
                .filter
                .clone()
                .update(cx, |f, cx| f.set_value("Linux", cx));
            assert_eq!(
                phone.read(cx).catalogue_list.filter.read(cx).value(),
                "Studio"
            );
        })
        .unwrap();
        // iOS delivers a system edge gesture instead of ordinary touch events.
        test.update_window(window.into(), |_, w, cx| {
            for (phase, progress) in [
                (BackGesturePhase::Started, 0.),
                (BackGesturePhase::Progressed, 0.7),
                (BackGesturePhase::Committed, 1.),
            ] {
                w.dispatch_event(
                    PlatformInput::BackGesture(BackGestureEvent {
                        phase,
                        progress,
                        start_position: point(px(4.), px(200.)),
                    }),
                    cx,
                );
            }
        })
        .unwrap();
        assert_page(test, Page::Terminal);
        draw(test, "after-switch");
        tap(test, width - 32., 30.);
        draw(test, "menu");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(s.page == Page::Menu);
                let notes = crate::sample::notes();
                s.todo = Some(todo::Notes::new(notes, cx));
                s.page = Page::Todo;
                cx.notify();
            });
        })
        .unwrap();
        draw(test, "todo");
        if width == 390. {
            let changed = |test: &mut HeadlessAppContext| {
                test.update_window(window.into(), |root, _, cx| {
                    root.downcast::<Phone>()
                        .unwrap()
                        .read(cx)
                        .todo
                        .as_ref()
                        .unwrap()
                        .changed(cx)
                })
                .unwrap()
            };
            tap(test, width - 40., 406.);
            draw(test, "removed-prompt");
            assert!(changed(test));
            swipe(test, 6., width - 16., 340.);
            assert_page(test, Page::Confirm(Confirm::DiscardNotes));
            draw(test, "unsaved-notes");
            tap(test, 28., 26.);
            draw(test, "keep-notes");
            assert_page(test, Page::Todo);
            assert!(changed(test));
            tap(test, width - 59., 726.);
            draw(test, "restored-prompt");
            assert!(
                !changed(test),
                "Undo restores prompt identity, position and text"
            );
        }
        tap(test, 28., 26.);
        draw(test, "return-menu");
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                assert!(s.page == Page::Menu && s.todo.is_none());
                s.platform = Some(test_platform());
                s.page = Page::Files;
                let data = crate::sample::files();
                s.file_event(&json!({"event":"files","files":data}));
                assert_eq!(s.files.list.as_ref().unwrap().len(), 3);
                cx.notify();
            });
        })
        .unwrap();
        let file_list = draw(test, "files");
        if width == 390. {
            touch(test, TouchPhase::Started, 124., 296.);
            test.advance_clock(Duration::from_millis(700));
            touch(test, TouchPhase::Ended, 124., 296.);
            let first = draw(test, "select-file");
            tap(test, 124., 362.);
            let selected = draw(test, "select-multiple");
            assert!(first != file_list && first != selected);
            tap(test, width - 30., 26.);
            draw(test, "opening-confirmation");
            test.advance_clock(Duration::from_millis(350));
            assert!(draw(test, "confirm-removal") != selected);
            tap(test, 178., 805.);
            draw(test, "closing-confirmation");
            test.advance_clock(Duration::from_millis(350));
            assert!(
                draw(test, "cancel-removal") == selected,
                "cancel preserves selection"
            );
            swipe(test, 6., width - 16., 300.);
            assert!(draw(test, "selection-stays") == selected);
            tap(test, 25., 25.);
            assert!(draw(test, "clear-selection") == file_list);
        }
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
        swipe(test, 6., width - 16., 320.);
        assert!(draw(test, "back-files") == file_list);
        swipe(test, 6., width - 16., 320.);
        assert_page(test, Page::Menu);
        draw(test, "back-menu");
        touch(test, TouchPhase::Started, 6., 300.);
        touch(test, TouchPhase::Moved, width - 16., 300.);
        draw(test, "reveal-terminal");
        touch(test, TouchPhase::Ended, width - 16., 300.);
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

/// Run the actual paint and focus cycle with a recorder in place of UIKit/JNI.
/// Sending the initial value again would reset selection. Insets and IME
/// updates must preserve the same control, including during composition.
pub fn exercise_editor(test: &mut HeadlessAppContext) {
    use std::cell::RefCell;

    #[derive(Default)]
    struct Host {
        initial: Vec<(EditorKind, String)>,
        focused: Option<bool>,
        snapshot: Option<Snapshot>,
    }
    thread_local! { static HOST: RefCell<Host> = RefCell::default(); }
    let host = NativeEditor {
        layout: |frame| {
            HOST.with_borrow_mut(|host| {
                if let Some(text) = frame.initial {
                    host.initial.push((frame.kind, text.to_owned()));
                }
                host.focused = Some(frame.focused);
            })
        },
        hide: || {
            HOST.with_borrow_mut(|host| {
                host.snapshot = None;
                host.focused = None;
            })
        },
        read: || HOST.with_borrow_mut(|host| host.snapshot.take()),
        insert: |_| unreachable!(),
    };
    let window = test
        .open_window(size(px(390.), px(844.)), |w, cx| {
            cx.new(|cx| catalogue(w, cx).with_editor(host, w, cx))
        })
        .unwrap();
    let draw = |test: &mut HeadlessAppContext| {
        test.run_until_parked();
        test.update_window(window.into(), |_, w, cx| w.draw(cx).clear(cx))
            .unwrap();
    };
    let edit = |text: &str, marked, submitted| {
        HOST.with_borrow_mut(|host| {
            host.snapshot = Some(Snapshot {
                text: text.into(),
                marked,
                focused: true,
                submitted,
                lines: 1,
            })
        });
        NativeEditor::changed();
    };
    draw(test);
    HOST.with_borrow(|h| {
        assert_eq!(h.focused, Some(false));
        assert_eq!(h.initial, [(EditorKind::Search, String::new())]);
    });
    let filter = test
        .update_window(window.into(), |root, _, cx| {
            root.downcast::<Phone>()
                .unwrap()
                .read(cx)
                .catalogue_list
                .filter
                .clone()
        })
        .unwrap();
    edit("zhong", true, false);
    draw(test);
    test.update(|cx| assert!(filter.read(cx).value().is_empty()));
    edit("中", false, false);
    draw(test);
    test.update_window(window.into(), |root, w, cx| {
        assert!(filter.read(cx).focus_handle(cx).is_focused(w));
        assert_eq!(filter.read(cx).value(), "中");
        root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
            s.surface_insets = Some((
                Edges {
                    bottom: px(320.),
                    ..Default::default()
                },
                true,
            ));
            cx.notify();
        });
    })
    .unwrap();
    draw(test);
    edit("中文", false, true);
    draw(test);
    HOST.with_borrow(|h| {
        assert_eq!(h.initial.len(), 1);
        assert_eq!(h.focused, Some(false));
    });
    test.update(|cx| {
        assert_eq!(filter.read(cx).value(), "中文");
        // Simulate an edit that's in the old native control just before
        // Clear commits, with its notification still in the queue.
        filter.update(cx, |f, cx| {
            edit("stale", false, false);
            f.clear(cx);
        });
    });
    draw(test);
    HOST.with_borrow(|h| assert_eq!(h.initial.len(), 2));
    // Both pages use the native search control, but own different queries.
    let history = |test: &mut HeadlessAppContext, open: bool| {
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                if open {
                    s.open_history(w, cx);
                } else {
                    s.history_back(w, cx);
                }
            });
        })
        .unwrap();
        draw(test);
    };
    history(test, true);
    edit("构建", false, false);
    draw(test);
    history(test, false);
    history(test, true);
    HOST.with_borrow(|h| {
        assert_eq!(
            h.initial.last().unwrap(),
            &(EditorKind::Search, "构建".into())
        );
    });
    history(test, false);
    test.update_window(window.into(), |root, w, cx| {
        assert_eq!(filter.read(cx).value(), "");
        root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
            s.preview(w, cx);
            s.set_tool(Tool::Find, w, cx);
        });
    })
    .unwrap();
    draw(test);
    HOST.with_borrow(|h| {
        assert_eq!(h.initial.last().unwrap().0, EditorKind::Find);
        assert_eq!(h.focused, Some(true));
    });
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Phone>()
            .unwrap()
            .update(cx, |s, cx| s.set_tool(Tool::None, w, cx));
    })
    .unwrap();
    draw(test);
    HOST.with_borrow(|h| assert_eq!(h.focused, None));
}

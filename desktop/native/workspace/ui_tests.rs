use super::*;
use crate::prefs::{DEFAULT_FONT_SIZE, Preferences, ShellProfile};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

// Move within the active tab's slot. Its face, including the close button, follows
// the grab point while the strip, other tabs, window controls and terminal stay put.
fn check_tab_drag(ws: &Entity<Workspace>, w: &mut Window, cx: &mut App) -> anyhow::Result<()> {
    let geometry = |s: &Workspace| {
        (
            (0..s.tabs.len())
                .map(|i| s.drag.strip.bounds_for_item(i).unwrap())
                .collect::<Vec<_>>(),
            s.drag.strip.offset(),
            s.drag.strip.bounds(),
            s.drag.empty_bar.bounds(),
            s.watches[&s.tabs[s.current].active].1.bounds(),
        )
    };
    let initial = geometry(ws.read(cx));
    let mut tab = initial.0[ws.read(cx).current];
    tab.origin += initial.1;
    let tab_start = tab.origin + point(tab.size.width * 0.4, tab.size.height * 0.5);
    let scale = w.scale_factor();
    let device = |v: Pixels| (f32::from(v) * scale).round() as u32;
    let face = |frame: &image::RgbaImage, origin: Point<Pixels>| {
        let size = tab.size;
        image::imageops::crop_imm(
            frame,
            device(origin.x + px(3.)),
            device(origin.y + px(7.)),
            device(size.width - px(6.)),
            // Include the bottom edge where the active tab meets the terminal.
            device(size.height - px(7.)),
        )
        .to_image()
    };
    let resting_face = face(&w.render_to_image()?, tab.origin);
    w.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            position: tab_start,
            button: MouseButton::Left,
            modifiers: Default::default(),
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    for (dx, dy) in [(-12., 0.), (-28., -3.)] {
        let delta = point(px(dx), px(dy));
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: tab_start + delta,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
            cx,
        );
        w.draw(cx).clear(cx);
        assert_eq!(
            geometry(ws.read(cx)),
            initial,
            "dragging resized the title bar or pane"
        );
        let origin = tab.origin + point(delta.x, px(0.));
        let moving_face = face(&w.render_to_image()?, origin);
        assert!(
            resting_face == moving_face,
            "the dragged tab face changed or lost the pointer"
        );
    }
    // The exposed end of the drop slot stays filled through its last row and corner.
    let frame = w.render_to_image()?;
    let right = device(tab.right()) - 1;
    let bottom = device(tab.bottom()) - 1;
    let inset = device(px(8.));
    let fill = frame.get_pixel(right - inset, bottom - inset);
    assert_eq!(
        frame.get_pixel(right - inset, bottom), fill,
        "gap below the drop slot"
    );
    assert_eq!(
        frame.get_pixel(right, bottom), fill,
        "rounded bottom of the drop slot"
    );
    w.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position: tab_start - point(px(28.), px(0.)),
            button: MouseButton::Left,
            modifiers: Default::default(),
            click_count: 1,
        }),
        cx,
    );
    w.draw(cx).clear(cx);
    assert_eq!(geometry(ws.read(cx)), initial);
    Ok(())
}

fn press_path(
    test: &mut HeadlessAppContext,
    window: AnyWindowHandle,
    path: &[Point<Pixels>],
) -> anyhow::Result<()> {
    test.update_window(window, |_, w, cx| {
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: path[0],
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        for &position in &path[1..] {
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }),
                cx,
            );
        }
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: *path.last().unwrap(),
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
    })?;
    Ok(())
}

pub fn exercise_workspace() -> anyhow::Result<()> {
    let mut test = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui::icons::LucideAssetSource::new()),
        gpui_platform::current_headless_renderer,
    );
    let init_test = |cx: &mut App| {
        crate::init(cx);
        let profile = if cfg!(windows) {
            ShellProfile {
                id: "fixture".into(),
                name: "Fixture".into(),
                executable: "cmd.exe".into(),
                args: vec!["/D".into(), "/Q".into()],
            }
        } else {
            ShellProfile {
                id: "fixture".into(),
                name: "Fixture".into(),
                executable: "/bin/sh".into(),
                args: vec![
                    "-c".into(),
                    r#"printf 'INITIAL-SIZE=%s\n' "$(stty size)"; exec /bin/sh -i"#.into(),
                ],
            }
        };
        cx.set_global(crate::hub::Hub {
            bridge: None,
            prefs: Some(Preferences {
                sound: false,
                profiles: vec![profile],
                ..Default::default()
            }),
            accounts: Value::Null,
            error: String::new(),
        })
    };
    test.update(init_test);
    let window = test.open_window(size(px(1024.), px(680.)), |w, cx| {
        cx.new(|cx| Workspace::new(false, w, cx))
    })?;
    let draw = |test: &mut HeadlessAppContext| {
        test.run_until_parked();
        test.update_window(window.into(), |_, w, cx| {
            w.draw(cx).clear(cx);
        })
        .unwrap();
    };
    draw(&mut test);
    let click = |test: &mut HeadlessAppContext, x: f32, y: f32| -> anyhow::Result<()> {
        press_path(test, window.into(), &[point(px(x), px(y))])
    };
    if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
        test.capture_screenshot(window.into())?
            .save(PathBuf::from(&dir).join("home.png"))?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>()
                .unwrap()
                .update(cx, |s, cx| s.show(Page::Settings, w, cx));
        })?;
        draw(&mut test);
        test.capture_screenshot(window.into())?
            .save(PathBuf::from(&dir).join("scrollback-settings.png"))?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                let origin = "https://outpost.example.org";
                s.accounts = json!({
                    "accounts": [{
                        "origin": origin,
                        "account": {"id": "acct-1"},
                        "canCreate": true
                    }]
                });
                s.create_form(origin.into(), "acct-1".into(), w, cx);
                s.event(
                    json!({
                        "event": "targets",
                        "origin": origin,
                        "accountId": "acct-1",
                        "targets": [
                            {"id": "m1", "name": "gpui-enhancement"},
                            {"id": "m2", "name": "linux-build-box"}
                        ]
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "options",
                        "origin": origin,
                        "accountId": "acct-1",
                        "target": "m1",
                        "tools": ["claude", "codex"],
                        "missing": []
                    }),
                    w,
                    cx,
                );
            });
        })?;
        draw(&mut test);
        test.capture_screenshot(window.into())?
            .save(PathBuf::from(&dir).join("create-session.png"))?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>()
                .unwrap()
                .update(cx, |s, cx| s.form.open_tool_menu(w, cx));
        })?;
        draw(&mut test);
        test.capture_screenshot(window.into())?
            .save(PathBuf::from(&dir).join("create-session-open.png"))?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>()
                .unwrap()
                .update(cx, |s, cx| s.show(Page::Home, w, cx));
        })?;
        // Only the agent changes. Identical frames would mean the marks failed to paint.
        let mut frames = Vec::new();
        for tool in [
            "claude",
            "codex",
            "kimi",
            "deepseek",
            "antigravity",
            "pi",
            "omp",
            "opencode",
            "nex",
        ] {
            test.update_window(window.into(), |root, _, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.accounts = json!({"recent":[{"id":"fixture","title":"Session","server":"example","tool":tool}]});
                    cx.notify();
                });
            })?;
            draw(&mut test);
            let frame = test.capture_screenshot(window.into())?;
            anyhow::ensure!(
                !frames.contains(&frame),
                "Recent sessions did not render a distinct {tool} icon"
            );
            frames.push(frame);
        }
    }
    {
        // Each recent session names its machine and server, and "Filter by"
        // narrows the list to one server or one machine.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as f64;
        let recent = json!({"recent":[
            {"id":"a","title":"billing","machine":"Workstation","server":"https://outpost.example.com","tool":"claude","lastConnectedAt":now - 240_000.},
            {"id":"b","title":"docs","machine":"GPU Box","server":"https://outpost.example.com","tool":"kimi","lastConnectedAt":now - 5_700_000.},
            {"id":"c","title":"pets · laptop","server":"http://127.0.0.1:6620","tool":"pi","lastConnectedAt":now - 93_600_000.}
        ]});
        let shown = |test: &mut HeadlessAppContext| -> anyhow::Result<Vec<String>> {
            draw(test);
            test.update_window(window.into(), |root, _, cx| {
                let s = root.downcast::<Workspace>().unwrap().read(cx);
                s.recent_rows_for_test()
            })
        };
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.accounts = recent.clone();
                cx.notify();
            });
        })?;
        assert_eq!(
            shown(&mut test)?,
            [
                "billing · Workstation · outpost.example.com",
                "docs · GPU Box · outpost.example.com",
                "pets · laptop · 127.0.0.1:6620"
            ]
        );
        if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
            test.update_window(window.into(), |root, _, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.overlay = Some(OverlayMenu::RecentFilter);
                    cx.notify();
                });
            })?;
            draw(&mut test);
            test.advance_clock(gpui::components::ANIM_FAST);
            draw(&mut test);
            let shot = test.capture_screenshot(window.into())?;
            shot.save(std::path::Path::new(&dir).join("recent-filter.png"))?;
        }
        for (filter, expected) in [
            (
                Some(RecentFilter::Server("https://outpost.example.com".into())),
                vec!["billing · Workstation · outpost.example.com", "docs · GPU Box · outpost.example.com"],
            ),
            (
                Some(RecentFilter::Machine {
                    server: "http://127.0.0.1:6620".into(),
                    machine: "laptop".into(),
                }),
                vec!["pets · laptop · 127.0.0.1:6620"],
            ),
            // A machine no longer in the list shows everything again.
            (
                Some(RecentFilter::Machine {
                    server: "http://127.0.0.1:6620".into(),
                    machine: "gone".into(),
                }),
                vec![
                    "billing · Workstation · outpost.example.com",
                    "docs · GPU Box · outpost.example.com",
                    "pets · laptop · 127.0.0.1:6620",
                ],
            ),
        ] {
            test.update_window(window.into(), |root, _, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.overlay = None;
                    s.recent_filter = filter.clone();
                    cx.notify();
                });
            })?;
            assert_eq!(shown(&mut test)?, expected, "{filter:?}");
        }
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, _| s.recent_filter = None);
        })?;
    }
    // The file viewer zooms and pans an image with the wheel, a pinch, a drag,
    // a double-click and keys.
    {
        let viewer = test.open_window(size(px(1000.), px(700.)), |w, cx| {
            cx.new(|cx| Workspace::new(false, w, cx))
        })?;
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_fn(1600, 1200, |x, y| {
            if (x / 100 + y / 100) % 2 == 0 {
                image::Rgba([40, 120, 200, 255])
            } else {
                image::Rgba([235, 235, 235, 255])
            }
        })
        .write_to(&mut png, image::ImageFormat::Png)?;
        let picture = Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png.into_inner(),
        ));
        let render = |test: &mut HeadlessAppContext| {
            test.run_until_parked();
            test.update_window(viewer.into(), |_, w, cx| w.draw(cx).clear(cx))
                .unwrap();
            test.run_until_parked();
        };
        test.update_window(viewer.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.local(None, w, cx);
                let pane = s.active().unwrap();
                pane.update(cx, |p, _| {
                    p.files = json!([{"id": "shot", "name": "shot.png", "mediaType": "image/png",
                        "size": 1, "createdAt": "2026-11-29T12:00:00.000Z"}]);
                });
                s.files.preview_id = Some("shot".into());
                s.set_preview(Some((picture.clone(), (1600, 1200))));
            });
        })?;
        render(&mut test);
        // Warm the decoded image so even the opening frame can show it.
        render(&mut test);
        let image_extent = |shot: &image::RgbaImage| {
            let mut extent = None::<(u32, u32, u32, u32)>;
            for (x, y, pixel) in shot.enumerate_pixels() {
                let [r, g, b, _] = pixel.0;
                if (35..=45).contains(&r) && (115..=125).contains(&g) && (195..=205).contains(&b) {
                    let (left, top, right, bottom) = extent.get_or_insert((x, y, x, y));
                    *left = (*left).min(x);
                    *top = (*top).min(y);
                    *right = (*right).max(x);
                    *bottom = (*bottom).max(y);
                }
            }
            extent
        };
        for key in ["inline-image:shot", "shot"] {
            test.update_window(viewer.into(), |root, w, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.files.preview_id = Some(key.into());
                    s.set_preview(Some((picture.clone(), (1600, 1200))));
                    cx.notify();
                });
                w.draw(cx).clear(cx);
            })?;
            let mut frames = vec![image_extent(&test.capture_screenshot(viewer.into())?)];
            for _ in 0..2 {
                render(&mut test);
                frames.push(image_extent(&test.capture_screenshot(viewer.into())?));
            }
            assert!(
                frames[0].is_some() && frames.iter().all(|frame| *frame == frames[0]),
                "{key}: expected stable image bounds from the opening frame, got {frames:?}"
            );
        }
        let state = |test: &mut HeadlessAppContext| {
            test.update_window(viewer.into(), |root, _, cx| {
                let s = root.downcast::<Workspace>().unwrap().read(cx);
                let bounds = s.files.stage.expect("the stage is measured");
                let stage = size(f32::from(bounds.size.width), f32::from(bounds.size.height));
                (bounds, s.files.view.unwrap(), stage)
            })
            .unwrap()
        };
        let (bounds, view, stage) = state(&mut test);
        assert!(view.fitted() && view.fit(stage) < 1.);
        let center = bounds.center();
        let dispatch = |test: &mut HeadlessAppContext, event: PlatformInput| {
            test.update_window(viewer.into(), |_, w, cx| {
                w.dispatch_event(event, cx);
            })
            .unwrap();
        };
        // A wheel notch up zooms in where the pointer is.
        let pointer = point(center.x + px(120.), center.y - px(80.));
        dispatch(
            &mut test,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: pointer,
                ..Default::default()
            }),
        );
        dispatch(
            &mut test,
            PlatformInput::Scroll(ScrollEvent {
                position: pointer,
                delta: ScrollDelta::Lines(point(0., 3.)),
                ..Default::default()
            }),
        );
        let (_, zoomed, _) = state(&mut test);
        let fit = view.fit(stage);
        assert!(
            (zoomed.scale(stage) / fit - 1.2).abs() < 0.01,
            "one notch is a fifth larger"
        );
        assert!(
            zoomed.offset.x < 0. && zoomed.offset.y > 0.,
            "the image grows away from the pointer"
        );
        // A pinch zooms further.
        dispatch(
            &mut test,
            PlatformInput::Pinch(PinchEvent {
                position: center,
                delta: 1.,
                ..Default::default()
            }),
        );
        let (_, pinched, _) = state(&mut test);
        assert!((pinched.scale(stage) / zoomed.scale(stage) - 2.).abs() < 0.01);
        assert!(pinched.can_pan(stage));
        // A drag moves it, by as much as the pointer moved.
        let start = center;
        let end = point(center.x - px(60.), center.y - px(40.));
        dispatch(
            &mut test,
            PlatformInput::MouseDown(MouseDownEvent {
                position: start,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
        );
        dispatch(
            &mut test,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: end,
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            }),
        );
        dispatch(
            &mut test,
            PlatformInput::MouseUp(MouseUpEvent {
                position: end,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
        );
        let (_, dragged, _) = state(&mut test);
        assert!((dragged.offset.x - (pinched.offset.x - 60.)).abs() < 0.5);
        assert!((dragged.offset.y - (pinched.offset.y - 40.)).abs() < 0.5);
        render(&mut test);
        if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
            test.capture_screenshot(viewer.into())?
                .save(PathBuf::from(&dir).join("image-viewer-zoomed.png"))?;
        }
        // 0 fits it again (animated), and a double-click shows it at its own size.
        test.update_window(viewer.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.zoom_image(|v, st| v.zoom_to(None, point(0., 0.), st), w, cx);
            });
        })?;
        let settle = |test: &mut HeadlessAppContext| {
            for _ in 0..40 {
                test.update_window(viewer.into(), |_, w, cx| {
                    w.simulate_next_frame(cx);
                })
                .unwrap();
                render(test);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        settle(&mut test);
        assert!(state(&mut test).1.fitted());
        dispatch(
            &mut test,
            PlatformInput::MouseDown(MouseDownEvent {
                position: center,
                button: MouseButton::Left,
                click_count: 2,
                ..Default::default()
            }),
        );
        settle(&mut test);
        let (_, actual, _) = state(&mut test);
        assert_eq!(actual.percent(stage), 100);
        // Right-clicking the image opens its context menu; Escape closes only the menu,
        // while Copy image (from the menu, Cmd/Ctrl+C, or Edit -> Copy) writes the image.
        dispatch(
            &mut test,
            PlatformInput::MouseDown(MouseDownEvent {
                position: center,
                button: MouseButton::Right,
                click_count: 1,
                ..Default::default()
            }),
        );
        render(&mut test);
        test.update_window(viewer.into(), |root, w, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert_eq!(s.overlay, Some(OverlayMenu::FileContext(center)));
            assert_eq!(s.files.preview_id.as_deref(), Some("shot"));
            w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
        })?;
        render(&mut test);
        test.update_window(viewer.into(), |root, _, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(s.overlay.is_none(), "Escape dismisses the context menu first");
            assert_eq!(
                s.files.preview_id.as_deref(),
                Some("shot"),
                "the image viewer stays open after dismissing its context menu"
            );
            cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
        })?;
        dispatch(
            &mut test,
            PlatformInput::MouseDown(MouseDownEvent {
                position: center,
                button: MouseButton::Right,
                click_count: 1,
                ..Default::default()
            }),
        );
        render(&mut test);
        test.update_window(viewer.into(), |_, w, cx| {
            w.dispatch_keystroke(Keystroke::parse("down").unwrap(), cx);
            let enter = Keystroke::parse("enter").unwrap();
            w.dispatch_keystroke(enter.clone(), cx);
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
        })?;
        render(&mut test);
        let assert_copied_picture = |cx: &App| {
            let clip = cx.read_from_clipboard().expect("clipboard holds the image");
            let copied = clip
                .entries()
                .iter()
                .find_map(|entry| match entry {
                    ClipboardEntry::Image(img) => Some(img),
                    _ => None,
                })
                .expect("clipboard contains an image entry");
            assert_eq!(copied.format(), picture.format());
            assert_eq!(copied.bytes(), picture.bytes());
        };
        test.update_window(viewer.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            assert!(ws.read(cx).overlay.is_none());
            assert_copied_picture(cx);
            cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
            let copy_key = if cfg!(target_os = "macos") {
                "cmd-c"
            } else {
                "ctrl-c"
            };
            w.dispatch_keystroke(Keystroke::parse(copy_key).unwrap(), cx);
            assert_copied_picture(cx);
            cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
            w.dispatch_action(Box::new(crate::menu::CopySelection), cx);
        })?;
        test.run_until_parked();
        test.update_window(viewer.into(), |_, w, cx| {
            assert_copied_picture(cx);
            // Escape with no context menu closes the session file viewer back to the files list.
            w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
        })?;
        render(&mut test);
        test.update_window(viewer.into(), |root, w, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            assert!(s.files.view.is_none() && s.files.preview.is_none());
            assert!(matches!(s.overlay, Some(OverlayMenu::Files(_))));
            w.remove_window();
        })?;
        test.run_until_parked();
    }
    // The file viewer lays out Markdown and text itself and asks the system's web view
    // for HTML and PDF. The test window has no web view, so the page says why.
    {
        let viewer = test.open_window(size(px(1000.), px(700.)), |w, cx| {
            cx.new(|cx| Workspace::new(false, w, cx))
        })?;
        let documents = [
            (
                "notes",
                "notes.md",
                files::DocumentContent::Markdown(
                    "# Release notes\n\n- **Faster** previews\n- [Guide](https://example.com)\n\n```rust\nfn main() {}\n```\n"
                        .into(),
                ),
            ),
            (
                "log",
                "build.txt",
                files::DocumentContent::Text("compiling outpost\nfinished in 3.2s\n".into()),
            ),
            #[cfg(web_view)]
            (
                "page",
                "report.html",
                files::DocumentContent::Page(
                    page_view::PageKind::Html,
                    Arc::new(b"<h1>Report</h1>".to_vec()),
                ),
            ),
            (
                "pdf",
                "report.pdf",
                files::DocumentContent::Page(page_view::PageKind::Pdf, Arc::new(b"%PDF-1.7".to_vec())),
            ),
        ];
        for (id, name, content) in documents {
            test.update_window(viewer.into(), |root, w, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    if s.active().is_none() {
                        s.local(None, w, cx);
                    }
                    s.active().unwrap().update(cx, |p, _| {
                        p.files = json!([{"id": id, "name": name, "mediaType": "application/octet-stream",
                            "size": 64, "createdAt": "2026-12-02T12:00:00.000Z"}]);
                    });
                    s.files.preview_id = Some(id.into());
                    s.set_preview(None);
                    s.show_document(content, cx);
                });
            })?;
            // The first frame lays a page out and asks for its web view after it.
            for _ in 0..2 {
                test.run_until_parked();
                test.update_window(viewer.into(), |_, w, cx| w.draw(cx).clear(cx))?;
            }
            if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
                test.capture_screenshot(viewer.into())?
                    .save(PathBuf::from(&dir).join(format!("file-viewer-{id}.png")))?;
            }
            test.update_window(viewer.into(), |root, w, cx| {
                let ws = root.downcast::<Workspace>().unwrap();
                match (id, &ws.read(cx).files.document) {
                    ("notes", Some(files::Document::Markdown(text))) => {
                        assert!(text.starts_with("# Release notes"));
                        let expected = text.to_string();
                        ws.update(cx, |s, cx| assert!(s.copy_viewer_text(cx)));
                        assert_eq!(
                            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
                            Some(expected.as_str())
                        );
                    }
                    ("log", Some(files::Document::Text(state))) => {
                        let state = state.clone();
                        assert_eq!(state.read(cx).text().as_ref(), "compiling outpost\nfinished in 3.2s\n");
                        // Selecting text lets Cmd/Ctrl+C copy the selection and first Escape clear it.
                        state.update(cx, |t, cx| {
                            t.set_selection(0..9, cx);
                            t.focus_handle(cx).focus(w, cx);
                        });
                        cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
                        let copy_key = if cfg!(target_os = "macos") {
                            "cmd-c"
                        } else {
                            "ctrl-c"
                        };
                        w.dispatch_keystroke(Keystroke::parse(copy_key).unwrap(), cx);
                        assert_eq!(
                            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
                            Some("compiling")
                        );
                        w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
                        assert!(!state.read(cx).has_selection(), "first Escape clears selection");
                        assert_eq!(ws.read(cx).files.preview_id.as_deref(), Some("log"));
                        // Edit -> Select all works even when Workspace holds focus; Escape clears it first.
                        let focus = ws.read(cx).focus.clone();
                        focus.focus(w, cx);
                        w.dispatch_action(Box::new(crate::menu::SelectAll), cx);
                    }
                    ("page" | "pdf", Some(files::Document::Page(page))) => {
                        assert!(page.failure().is_some(), "the test window has no web view")
                    }
                    _ => panic!("{name} is not shown as a document"),
                }
            })?;
            if id == "log" {
                test.run_until_parked();
                test.update_window(viewer.into(), |root, w, cx| {
                    let ws = root.downcast::<Workspace>().unwrap();
                    let Some(files::Document::Text(state)) = &ws.read(cx).files.document else {
                        panic!("expected text document");
                    };
                    let state = state.clone();
                    assert!(
                        state.read(cx).has_selection(),
                        "SelectAll failed: preview_id={:?}, ws_focused={}, st_focused={}, has_focus={}, selected={:?}",
                        ws.read(cx).files.preview_id,
                        ws.read(cx).focus.is_focused(w),
                        state.read(cx).focus_handle(cx).is_focused(w),
                        w.focused(cx).is_some(),
                        state.read(cx).selected_range(),
                    );
                    w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
                    assert!(!state.read(cx).has_selection());
                    assert_eq!(ws.read(cx).files.preview_id.as_deref(), Some("log"));
                    // Second Escape closes the viewer.
                    w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
                    assert!(ws.read(cx).files.preview_id.is_none());
                    assert!(ws.read(cx).files.document.is_none());
                })?;
            }
        }
        test.update_window(viewer.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.close_viewer(w, cx);
                assert!(s.files.document.is_none(), "closing the viewer drops its document");
            });
            w.remove_window();
        })?;
        test.run_until_parked();
    }
    // Drive remote panes through the same focus and window activation callbacks as the app.
    let (bridge, commands) = Bridge::recording();
    let remote_window = test.open_window(size(px(700.), px(500.)), |w, cx| {
        cx.new(|cx| {
            let mut s = Workspace::new(false, w, cx);
            s.bridge = Some(bridge);
            s
        })
    })?;
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        ws.update(cx, |s, cx| {
            assert!(s.page == Page::Home);
            s.address.update(cx, |input, cx| input.set_value_silent(" 127.0.0.1:6620 ", cx));
            s.submit(w, cx);
            let login = commands.try_recv().unwrap();
            assert_eq!(login["op"], "login");
            assert_eq!(login["origin"], "127.0.0.1:6620");
            assert!(s.address.read(cx).value().is_empty());

            assert!(!s.can_add_local_server());
            assert!(!s.is_starting_local_server());
            let local = crate::service::accounts::LOCAL_SERVER_ORIGIN;
            s.accounts = json!({"localServerStarting":true,"localServerRunning":false,"accounts":[]});
            assert!(s.is_starting_local_server());
            assert!(!s.can_add_local_server());
            s.accounts = json!({"localServerStarting":true,"localServerRunning":true,"accounts":[{"origin":"https://example.com"}]});
            assert!(!s.is_starting_local_server());
            assert!(s.can_add_local_server());
            s.accounts["signIns"] = json!([{"origin":local}]);
            assert!(!s.can_add_local_server());
            s.accounts["signIns"] = json!([]);
            for origin in [local, "http://localhost:6620"] {
                s.accounts["accounts"] = json!([{"origin":origin}]);
                assert!(!s.can_add_local_server());
            }
            s.accounts = Value::Null;

            let origin = "https://example.com";
            s.create_form(origin.into(), "first".into(), w, cx);
            let targets_cmd = commands.try_recv().unwrap();
            assert_eq!(targets_cmd["op"], "targets");
            assert_eq!(targets_cmd["accountId"], "first");
            let templates_cmd = commands.try_recv().unwrap();
            assert_eq!(templates_cmd["op"], "templates");
            assert_eq!(templates_cmd["accountId"], "first");
            // Receiving targets auto-selects the first machine and probes its coding tools.
            s.event(
                json!({
                    "event":"targets",
                    "origin":origin,
                    "accountId":"first",
                    "targets":[{"id":"machine","name":"dev-box"},{"id":"other","name":"gpu-box"}]
                }),
                w,
                cx,
            );
            assert_eq!(s.form.target, "machine");
            let probe = commands.try_recv().unwrap();
            assert_eq!(probe["op"], "options");
            assert_eq!(probe["target"], "machine");
            s.form
                .name
                .update(cx, |name, cx| name.set_value_silent("Review", cx));
            s.form.set_directory_silent("/work", cx);
            // Remote directory suggestions round-trip through PathInputState.
            s.form.open_directory_suggestions(cx);
            let mut options = json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":["codex","claude"],"missing":["bash"]});
            s.event(options.clone(), w, cx);
            s.submit(w, cx);
            assert!(!s.form_ready());
            assert!(commands.try_recv().is_err());
            // Core software ready, but no coding tools installed yet.
            s.event(
                json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":[],"missing":[]}),
                w,
                cx,
            );
            assert!(!s.form_ready());
            options["missing"] = json!([]);
            s.event(options, w, cx);
            assert!(s.form_ready());
            assert_eq!(s.form.tool, "codex");
            // Switching coding tool through the searchable ComboBox updates the selected tool.
            s.form.select_tool("claude", cx);
            // Custom program args, createDirectory, and env vars are validated and submitted.
            s.form.set_create_directory(true);
            s.form.set_args_silent("--verbose --model opus", cx);
            s.form.push_env("API_MODE", "fast", cx);
            s.form.push_env("API_MODE", "dup", cx);
            // The server checks the form with the web's checks and the service answers with an error.
            s.submit(w, cx);
            let rejected = commands.try_recv().unwrap();
            assert_eq!(rejected["op"], "create");
            assert_eq!(
                rejected["form"]["draft"]["env"],
                json!([{"name":"API_MODE","value":"fast"},{"name":"API_MODE","value":"dup"}])
            );
            assert!(s.form.busy);
            s.event(
                json!({"event":"error","window":1,"message":"Environment variable names must be unique."}),
                w,
                cx,
            );
            assert!(s.message.contains("unique"));
            assert!(!s.form.busy);
        });
        w.draw(cx).clear(cx);
    })?;
    test.run_until_parked();
    // Drain the debounced directory lookup command if it fired and resolve it.
    std::thread::sleep(Duration::from_millis(260));
    test.run_until_parked();
    if let Ok(dir_cmd) = commands.try_recv() {
        assert_eq!(dir_cmd["op"], "directories");
        assert_eq!(dir_cmd["target"], "machine");
        assert_eq!(dir_cmd["path"], "/work");
        let req_id = dir_cmd["id"].as_u64().unwrap();
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "directories",
                        "id": req_id,
                        "origin": "https://example.com",
                        "accountId": "first",
                        "target": "machine",
                        "path": "/work",
                        "directories": ["/work/outpost/", "/work/gpui/"],
                        "truncated": false
                    }),
                    w,
                    cx,
                );
            });
        })?;
        test.run_until_parked();
        test.update_window(remote_window.into(), |root, _, cx| {
            let entries = root
                .downcast::<Workspace>()
                .unwrap()
                .read(cx)
                .form
                .directory_entries(cx);
            assert_eq!(entries, vec!["/work/outpost/", "/work/gpui/"]);
        })?;
    }
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        ws.update(cx, |s, cx| {
            let origin = "https://example.com";
            assert_eq!(s.form.tool, "claude");
            // Replace duplicate env with a valid unique variable and submit.
            s.form.cancel_directory_lookups(false, cx);
            s.form.clear_env();
            s.form.set_directory_silent("/work/outpost/", cx);
            s.form.set_create_directory(true);
            s.form.set_args_silent("--verbose --model opus", cx);
            s.form.push_env("API_MODE", "fast", cx);
            s.form.push_env("EXTRA_FLAG", "1", cx);
            s.submit(w, cx);
            let created = commands.try_recv().unwrap();
            assert_eq!(created["op"], "create");
            assert_eq!(created["accountId"], "first");
            assert_eq!(created["form"]["tool"], "claude");
            assert_eq!(created["form"]["name"], "Review");
            assert_eq!(created["form"]["rootDir"], "/work/outpost/");
            assert_eq!(created["form"]["createDirectory"], true);
            assert_eq!(created["form"]["draft"]["args"], "--verbose --model opus");
            assert_eq!(
                created["form"]["draft"]["env"],
                json!([{"name":"API_MODE","value":"fast"},{"name":"EXTRA_FLAG","value":"1"}])
            );
            s.event(
                json!({"event":"accounts","accounts":[{"origin":origin,"account":{"id":"second"},"canCreate":true}]}),
                w,
                cx,
            );
            assert!(s.page == Page::Home);
        });
    })?;
    let focused = || {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|c| c["op"] == "focus")
            .map(|c| (c["pane"].as_u64().unwrap(), c["active"].as_bool().unwrap()))
            .collect::<Vec<_>>()
    };
    let open_remote = |test: &mut HeadlessAppContext, id| -> anyhow::Result<()> {
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({"event":"opened","pane":id,"title":"test","server":"https://example.com"}),
                    w,
                    cx,
                )
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        Ok(())
    };
    open_remote(&mut test, 1)?;
    test.update_window(remote_window.into(), |_, w, _| w.activate_window())?;
    test.run_until_parked();
    assert_eq!(focused(), vec![(1, true)]);
    open_remote(&mut test, 2)?;
    let mut switched = focused();
    switched.sort_unstable();
    assert_eq!(switched, vec![(1, false), (2, true)]);
    // Edit session: the pane's session fills the form New session uses, and saving sends that form.
    let origin = "https://example.com";
    test.update_window(remote_window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            let id = s.remote[&2];
            s.open_edit_session(id, w, cx);
            assert!(s.page == Page::SessionForm);
            assert!(!s.form_ready(), "nothing to save before the settings arrive");
            let asked = std::iter::from_fn(|| commands.try_recv().ok())
                .find(|c| c["op"] == "editSession")
                .unwrap();
            assert_eq!(asked["pane"], 2);
            s.event(
                json!({
                    "event": "sessionSettings", "pane": 2, "origin": origin, "accountId": "first",
                    "target": "machine", "name": "Billing", "tool": "claude", "rootDir": "/work/billing",
                    "conversation": "c1", "delivery": "manual",
                    "draft": {"instructions": "Be brief.", "model": "opus", "mode": "", "servers": "",
                              "args": "--verbose", "env": [{"name": "API_MODE", "value": "fast"}]},
                    "conversations": {"claude": "c1", "codex": "x9"}
                }),
                w,
                cx,
            );
            assert!(s.form_ready());
            let checked = std::iter::from_fn(|| commands.try_recv().ok())
                .find(|c| c["op"] == "options")
                .unwrap();
            assert_eq!(checked["target"], "machine");
            // The machine no longer reports the session's tool; the session keeps it.
            s.event(
                json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":["codex"],"missing":[]}),
                w,
                cx,
            );
            assert_eq!(s.form.tool, "claude");
            assert_eq!(s.form.conversation_value(cx), "c1");
            s.form.select_tool("codex", cx);
        });
        w.draw(cx).clear(cx);
    })?;
    test.run_until_parked();
    test.update_window(remote_window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            assert_eq!(s.form.tool, "codex");
            assert_eq!(
                s.form.conversation_value(cx),
                "x9",
                "a tool resumes what it last had here"
            );
            s.form
                .name
                .update(cx, |name, cx| name.set_value_silent("Billing API", cx));
            s.submit(w, cx);
            let saved = std::iter::from_fn(|| commands.try_recv().ok())
                .find(|c| c["op"] == "saveSession")
                .unwrap();
            assert_eq!(saved["pane"], 2);
            assert_eq!(saved["form"]["name"], "Billing API");
            assert_eq!(saved["form"]["tool"], "codex");
            assert_eq!(saved["form"]["rootDir"], "/work/billing");
            assert_eq!(saved["form"]["conversation"], "x9");
            assert_eq!(saved["form"]["delivery"], "manual");
            assert_eq!(saved["form"]["draft"]["instructions"], "Be brief.");
            assert_eq!(saved["form"]["draft"]["model"], "opus");
            assert_eq!(
                saved["form"]["draft"]["env"],
                json!([{"name":"API_MODE","value":"fast"}])
            );
            assert!(!s.form_ready(), "one save at a time");
            s.event(
                json!({"event":"sessionSaved","pane":2,"restart":false}),
                w,
                cx,
            );
            assert!(s.page == Page::Terminal);
            assert!(s.form.editing.is_none());
            // New session starts from an empty form again.
            s.create_form(origin.into(), "first".into(), w, cx);
            assert!(s.form.editing.is_none());
            assert_eq!(s.form.name.read(cx).value(), "");
            s.dismiss_page(w, cx);
        });
    })?;
    test.run_until_parked();
    let _ = focused();
    // Fork Outpost session: New session filled in from the pane's session, without its
    // conversation, titled as a fork; it creates a new session, never saves the old one.
    test.update_window(remote_window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            let id = s.remote[&2];
            let _ = std::iter::from_fn(|| commands.try_recv().ok()).count();
            s.open_fork_session(id, w, cx);
            assert!(s.page == Page::SessionForm);
            assert!(s.form.editing.is_none());
            assert!(!s.form_ready(), "nothing to create before the settings arrive");
            assert_eq!(
                std::iter::from_fn(|| commands.try_recv().ok())
                    .find(|c| c["op"] == "editSession")
                    .unwrap()["pane"],
                2
            );
            s.event(
                json!({
                    "event": "sessionSettings", "pane": 2, "origin": origin, "accountId": "first",
                    "target": "machine", "name": "Billing", "tool": "claude", "rootDir": "/work/billing",
                    "conversation": "c1", "delivery": "manual",
                    "draft": {"instructions": "Be brief.", "model": "opus", "mode": "", "servers": "",
                              "args": "--verbose", "env": [{"name": "API_MODE", "value": "fast"}]},
                    "conversations": {"claude": "c1"},
                    "taken": ["Billing", "Billing (fork)"]
                }),
                w,
                cx,
            );
            assert!(s.form.editing.is_none(), "a fork is a new session");
            assert_eq!(s.form.name.read(cx).value(), "Billing (fork 2)", "the first free fork name");
            assert_eq!(s.form.conversation_value(cx), "");
            assert!(matches!(
                &s.form.forking,
                Some(session_form::Fork::Of { remote: 2, name, root }) if name == "Billing" && root == "/work/billing"
            ));
            // The directory follows the branch, to a worktree beside the source and back;
            // a directory the user types stays.
            assert_eq!(s.form.directory_value(cx), "/work/billing");
            s.form.set_branch_for_test("feature/NewLogin", cx);
            s.follow_fork_branch(cx);
            assert_eq!(s.form.directory_value(cx), "/work/billing-feature-new-login");
            s.form.set_branch_for_test("", cx);
            s.follow_fork_branch(cx);
            assert_eq!(s.form.directory_value(cx), "/work/billing");
            s.form.set_directory_silent("/work/chosen", cx);
            s.form.set_branch_for_test("feature/manual", cx);
            s.follow_fork_branch(cx);
            assert_eq!(s.form.directory_value(cx), "/work/chosen");
            s.form.set_directory_silent("/work/billing-feature-manual", cx);
            let asked: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
            assert!(asked.iter().any(|c| c["op"] == "targets" && c["accountId"] == "first"));
            assert!(asked.iter().any(|c| c["op"] == "options" && c["target"] == "machine"));
            s.event(
                json!({"event":"targets","origin":origin,"accountId":"first","targets":[{"id":"machine","name":"dev-box"}]}),
                w,
                cx,
            );
            s.event(
                json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":["codex","claude"],"missing":[]}),
                w,
                cx,
            );
            assert_eq!(s.form.target, "machine");
            assert_eq!(s.form.tool, "claude", "the fork keeps the session's coding tool");
            assert!(s.form_ready());
            s.form.cancel_directory_lookups(false, cx);
            s.submit(w, cx);
            let commands_sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
            assert!(!commands_sent.iter().any(|c| c["op"] == "saveSession"));
            let created = commands_sent.iter().find(|c| c["op"] == "create").expect("a new session");
            assert_eq!(created["target"], "machine");
            assert_eq!(created["form"]["name"], "Billing (fork 2)");
            assert_eq!(created["form"]["tool"], "claude");
            assert_eq!(created["form"]["rootDir"], "/work/billing-feature-manual");
            assert!(created["form"].get("conversation").is_none(), "{created}");
            assert_eq!(created["form"]["fork"], json!({"pane": 2, "branch": "feature/manual"}));
            assert_eq!(created["form"]["draft"]["instructions"], "Be brief.");
            assert_eq!(created["form"]["draft"]["model"], "opus");
            assert_eq!(created["form"]["draft"]["args"], "--verbose");
            assert_eq!(created["form"]["draft"]["env"], json!([{"name":"API_MODE","value":"fast"}]));
            // The next plain New session is not a fork.
            s.form.busy = false;
            s.create_form(origin.into(), "first".into(), w, cx);
            assert!(s.form.forking.is_none());
            s.dismiss_page(w, cx);
        });
    })?;
    test.run_until_parked();
    let _ = focused();
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        ws.update(cx, |s, cx| {
            s.show(Page::Settings, w, cx);
            s.prefs.unlimited_scrollback = true;
            s.prefs.image_paste_quality = crate::prefs::ImagePasteQuality::Bandwidth;
            s.settings(cx);
            let pane = s.active().unwrap();
            pane.update(cx, |p, cx| {
                assert_eq!(p.image_paste_quality, crate::prefs::ImagePasteQuality::Bandwidth);
                p.reset(40, 8);
                p.feed(b"FIRST-RETAINED-ROW\r\n", cx);
                p.feed(&b"row\r\n".repeat(25_000), cx);
                p.geometry(25, 6);
                p.find("FIRST-RETAINED-ROW", true, cx);
                assert_eq!(p.active_match_text().as_deref(), Some("FIRST-RETAINED-ROW"));
                p.feed(b"\x1b[?1049hALT", cx);
            });
            s.prefs.unlimited_scrollback = false;
            s.history_input
                .update(cx, |i, cx| i.set_value_silent("42", cx));
            s.save_history_limit(w, cx);
            assert_eq!(s.prefs.history(), 42);
            assert!(s.prefs.is_custom());
            pane.update(cx, |p, cx| {
                p.feed(b"\x1b[?1049l", cx);
                p.find("FIRST-RETAINED-ROW", true, cx);
                assert!(p.active_match_text().is_none());
                p.find("row", false, cx);
                assert_eq!(p.active_match_text().as_deref(), Some("row"));
                p.clear_search(cx);
                // Live OSC 7770 open-session request triggers an openSession command over the bridge.
                p.restoring = false;
                p.feed(
                    b"\x1b]7770;outpost;open-session;eyJ2IjoxLCJzZXNzaW9uSWQiOiJhZmIyZjA0YS0yY2ZhLTQ3OTMtYmMyZi02NDc2NWQyZmVhZTciLCJuYW1lIjoiYnVpbGQiLCJ0b29sIjoiYW50aWdyYXZpdHkiLCJob3N0bmFtZSI6IldPUktTVEFUSU9OIn0\x07",
                    cx,
                );
            });
            s.reset_terminal_settings(cx);
            assert_eq!(pane.read(cx).image_paste_quality, crate::prefs::ImagePasteQuality::Auto);
            assert!(!s.prefs.is_custom());
            assert_eq!(s.prefs.history(), crate::terminal::DEFAULT_HISTORY);
        })
    })?;
    test.run_until_parked();
    let open_cmd = std::iter::from_fn(|| commands.try_recv().ok())
        .find(|c| c["op"] == "openSession")
        .expect("OSC 7770 must emit openSession command");
    assert_eq!(open_cmd["sessionId"], "afb2f04a-2cfa-4793-bc2f-64765d2feae7");
    assert_eq!(open_cmd["name"], "build");
    assert_eq!(open_cmd["hostname"], "WORKSTATION");
    // An inline image placement tags its cells and moves the cursor as the machine
    // did; painting asks the session for the image, which then decodes for drawing.
    const IMAGE: &str = "0123456789abcdef0123456789abcdef";
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        ws.update(cx, |s, cx| s.show(Page::Terminal, w, cx));
        let pane = ws.read(cx).active().unwrap();
        pane.update(cx, |p, cx| {
            p.reset(40, 8);
            p.connection = ConnectionState::Connected;
            p.grid_visible = true;
            // Inside a synchronized update, as Kimi Code draws: the held output
            // applies before the image, so it sits where the program moved to.
            p.feed(b"\x1b[?2026hab", cx);
            p.feed(format!("\x1b]7502;{IMAGE};4;3\x07X\x1b[?2026l").as_bytes(), cx);
            assert_eq!(p.cursor_cell(), (2, 3));
            let tile = |row: usize| Some(format!("outpost-image:{IMAGE}/{row}/2/4/3"));
            assert_eq!(p.cell_link(0, 2), tile(0));
            assert_eq!(p.cell_link(1, 5), tile(1));
            assert_eq!(p.cell_link(0, 6), None);
            // The X wrote over the image's last row, first cell.
            assert_eq!(p.cell_link(2, 2), None);
            assert_eq!(p.cell_link(2, 3), tile(2));
        });
    })?;
    test.update_window(remote_window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
    test.run_until_parked();
    let requested = std::iter::from_fn(|| commands.try_recv().ok())
        .find(|c| c["op"] == "inlineImage")
        .expect("painting an image tile must ask the session for its bytes");
    assert_eq!(requested["id"], IMAGE);
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(8, 6, image::Rgba([0, 128, 255, 255]))
        .write_to(&mut png, image::ImageFormat::Png)?;
    test.update_window(remote_window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            let pane = requested["pane"].as_u64().unwrap();
            s.service_event(
                crate::service::ServiceEvent::InlineImage {
                    pane,
                    id: IMAGE.into(),
                    mime: "image/png".into(),
                    data: bytes::Bytes::copy_from_slice(png.get_ref()),
                },
                w,
                cx,
            );
        })
    })?;
    test.run_until_parked();
    // A plain click on the image opens it in the image viewer.
    let on_image = test.update_window(remote_window.into(), |root, w, cx| {
        let pane = root.downcast::<Workspace>().unwrap().read(cx).active().unwrap();
        assert!(pane.read(cx).inline_image_ready(IMAGE));
        w.draw(cx).clear(cx);
        let p = pane.read(cx);
        let cell = p.cell_for_test();
        p.bounds_for_test().origin + point(cell.width * 3.5, cell.height * 0.5)
    })?;
    test.update_window(remote_window.into(), |root, w, cx| {
        // The viewer last measured a smaller window. Opening it forgets that stage,
        // so the image is placed for the stage as it is now.
        root.downcast::<Workspace>().unwrap().update(cx, |s, _| {
            s.files.stage = Some(Bounds::new(point(px(8.), px(68.)), size(px(300.), px(200.))));
            s.set_preview(None);
            assert_eq!(s.files.stage, None);
            s.files.stage = Some(Bounds::new(point(px(8.), px(68.)), size(px(300.), px(200.))));
        });
        for (down, up) in [(true, false), (false, true)] {
            if down {
                w.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position: on_image,
                        button: MouseButton::Left,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
            }
            if up {
                w.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: on_image,
                        button: MouseButton::Left,
                        modifiers: Default::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            }
        }
    })?;
    test.run_until_parked();
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        let s = ws.read(cx);
        assert_eq!(
            s.files.preview_id.as_deref(),
            Some(format!("inline-image:{IMAGE}").as_str())
        );
        assert_eq!(s.files.view.map(|v| v.natural), Some(size(8., 6.)));
        w.draw(cx).clear(cx);
    })?;
    type Point2 = (f32, f32);
    // Where the 8 x 6 image is drawn, and the stage's center, in device pixels.
    let placed = |test: &mut HeadlessAppContext| -> anyhow::Result<(Option<Point2>, Point2)> {
        let (bounds, scale) = test.update_window(remote_window.into(), |root, w, cx| {
            let stage = root.downcast::<Workspace>().unwrap().read(cx).files.stage;
            (stage.expect("the viewer measured its stage"), w.scale_factor())
        })?;
        let shot = test.capture_screenshot(remote_window.into())?;
        let blue: Vec<(u32, u32)> = shot
            .enumerate_pixels()
            .filter(|(_, _, p)| p.0[0] < 20 && (100..160).contains(&p.0[1]) && p.0[2] > 230)
            .map(|(x, y, _)| (x, y))
            .collect();
        let span = |values: Vec<u32>| {
            let (low, high) = (*values.iter().min().unwrap(), *values.iter().max().unwrap());
            (low as f32 + high as f32 + 1.) / 2.
        };
        let image = (!blue.is_empty()).then(|| {
            (span(blue.iter().map(|p| p.0).collect()), span(blue.iter().map(|p| p.1).collect()))
        });
        let middle = |a: Pixels, b: Pixels| f32::from(a + b) / 2. * scale;
        Ok((image, (middle(bounds.left(), bounds.right()), middle(bounds.top(), bounds.bottom()))))
    };
    let centered = |(x, y): (f32, f32), (cx, cy): (f32, f32)| (x - cx).abs() <= 2. && (y - cy).abs() <= 2.;
    // Once drawn, the image is at the center of the stage this window lays out.
    test.run_until_parked();
    test.update_window(remote_window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
    let (image, middle) = placed(&mut test)?;
    let image = image.expect("the image is drawn");
    assert!(centered(image, middle), "image at {image:?}, stage center {middle:?}");
    // Right-click context menu on an inline terminal image copies it, and closing returns
    // directly to the terminal without opening the Session Files dropdown.
    let inline_center = test.update_window(remote_window.into(), |root, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
        root.downcast::<Workspace>()
            .unwrap()
            .read(cx)
            .files
            .stage
            .expect("inline stage bounds")
            .center()
    })?;
    test.update_window(remote_window.into(), |_, w, cx| {
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: inline_center,
                button: MouseButton::Right,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
    })?;
    test.run_until_parked();
    test.update_window(remote_window.into(), |root, w, cx| {
        w.draw(cx).clear(cx);
        let ws = root.downcast::<Workspace>().unwrap();
        assert_eq!(
            ws.read(cx).overlay,
            Some(OverlayMenu::FileContext(inline_center))
        );
    })?;
    test.run_until_parked();
    test.update_window(remote_window.into(), |_, w, cx| {
        w.dispatch_keystroke(Keystroke::parse("down").unwrap(), cx);
        let enter = Keystroke::parse("enter").unwrap();
        w.dispatch_keystroke(enter.clone(), cx);
        w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
    })?;
    test.run_until_parked();
    test.update_window(remote_window.into(), |root, w, cx| {
        w.draw(cx).clear(cx);
        let ws = root.downcast::<Workspace>().unwrap();
        let expected = ws.read(cx).files.preview.clone().expect("inline image open");
        let clip = cx.read_from_clipboard().expect("clipboard has inline image");
        let copied = clip
            .entries()
            .iter()
            .find_map(|entry| match entry {
                ClipboardEntry::Image(img) => Some(img),
                _ => None,
            })
            .expect("clipboard entry is an image");
        assert_eq!(copied.bytes(), expected.bytes());
        ws.update(cx, |s, cx| s.close_viewer(w, cx));
        assert!(ws.read(cx).files.preview_id.is_none());
        assert!(
            ws.read(cx).overlay.is_none(),
            "closing an inline image should not open the session files dropdown"
        );
        assert!(
            ws.read(cx).active().unwrap().read(cx).focus.is_focused(w),
            "closing an inline image restores terminal focus"
        );
    })?;
    test.update_window(remote_window.into(), |root, w, cx| {
        w.draw(cx).clear(cx);
        root.downcast::<Workspace>()
            .unwrap()
            .update(cx, |s, cx| s.show(Page::Terminal, w, cx));
    })?;
    // Codex puts a direct Kitty PNG above its prompt, and removes it when the draft changes.
    let mut preview = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(8, 6, image::Rgba([217, 19, 143, 255]))
        .write_to(&mut preview, image::ImageFormat::Png)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(preview.get_ref());
    let (first, last) = encoded.split_at(encoded.len() / 2);
    test.update_window(remote_window.into(), |root, _, cx| {
        let pane = root.downcast::<Workspace>().unwrap().read(cx).active().unwrap();
        pane.update(cx, |p, cx| {
            p.feed(b"\x1b[?2026h\x1b[3;6H", cx);
            p.feed(format!("\x1b_Ga=T,t=d,f=100,c=6,r=3,q=2,i=19,m=1,C=1;{first}\x1b\\").as_bytes(), cx);
            p.feed(format!("\x1b_Gm=0,q=2;{last}\x1b\\").as_bytes(), cx);
            assert_eq!(p.cursor_cell(), (2, 5), "Kitty C=1 keeps the cursor in place");
            p.feed(b"\x1b[7;1H[Image #1]\x1b[?2026l", cx);
        });
    })?;
    let preview_visible = |test: &mut HeadlessAppContext| -> anyhow::Result<bool> {
        test.run_until_parked();
        test.update_window(remote_window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
        let screenshot = test.capture_screenshot(remote_window.into())?;
        Ok(screenshot.pixels().any(|p| p.0[..3] == [217, 19, 143]))
    };
    assert!(preview_visible(&mut test)?, "the Kitty preview is painted");
    test.update_window(remote_window.into(), |root, _, cx| {
        let pane = root.downcast::<Workspace>().unwrap().read(cx).active().unwrap();
        pane.update(cx, |p, cx| {
            p.feed(b"\x1b_Ga=d,d=I,i=19,q=2;\x1b\\", cx);
            assert_eq!(p.cell_link(0, 2), Some(format!("outpost-image:{IMAGE}/0/2/4/3")));
        });
    })?;
    assert!(!preview_visible(&mut test)?, "deleting the placement removes the preview");
    // Managed terminals use the same fetch and paint path for both image formats.
    const PREVIEW: &str = "1123456789abcdef0123456789abcdef";
    test.update_window(remote_window.into(), |root, _, cx| {
        let pane = root.downcast::<Workspace>().unwrap().read(cx).active().unwrap();
        pane.update(cx, |p, cx| {
            p.feed(b"\x1b[3;6H", cx);
            p.feed(format!("\x1b]7502;{PREVIEW};6;3;fixed\x07").as_bytes(), cx);
            assert_eq!(p.cursor_cell(), (2, 5));
            assert_eq!(p.cell_link(4, 5), Some(format!("outpost-image:{PREVIEW}/2/5/6/3/fixed")));
        });
    })?;
    test.update_window(remote_window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
    test.run_until_parked();
    let requested = std::iter::from_fn(|| commands.try_recv().ok())
        .find(|c| c["op"] == "inlineImage" && c["id"] == PREVIEW)
        .expect("painting a managed Kitty preview must ask the session for its bytes");
    test.update_window(remote_window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.service_event(
                crate::service::ServiceEvent::InlineImage {
                    pane: requested["pane"].as_u64().unwrap(),
                    id: PREVIEW.into(),
                    mime: "image/png".into(),
                    data: bytes::Bytes::copy_from_slice(preview.get_ref()),
                },
                w,
                cx,
            );
        });
    })?;
    assert!(preview_visible(&mut test)?);
    test.update_window(remote_window.into(), |root, _, cx| {
        let pane = root.downcast::<Workspace>().unwrap().read(cx).active().unwrap();
        pane.update(cx, |p, cx| {
            p.feed(format!("\x1b]7502;remove;{PREVIEW}\x07").as_bytes(), cx);
            assert_eq!(p.cell_link(4, 5), None);
            assert_eq!(p.cell_link(0, 2), Some(format!("outpost-image:{IMAGE}/0/2/4/3")));
        });
    })?;
    assert!(!preview_visible(&mut test)?);
    // Transient inline image failures, reconnects during an in-flight load, and
    // concurrent placements recover cleanly without getting stuck blank.
    {
        const RETRY_A: &str = "2223456789abcdef0123456789abcdef";
        const RETRY_B: &str = "3323456789abcdef0123456789abcdef";
        const RETRY_C: &str = "4423456789abcdef0123456789abcdef";
        const GONE: &str = "5523456789abcdef0123456789abcdef";
        let drain_inline = || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| c["op"] == "inlineImage")
                .map(|c| c["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let _ = drain_inline();

        // While reconnecting, painting does not fire inlineImage fetches prematurely.
        test.update_window(remote_window.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            ws.update(cx, |s, cx| {
                s.event(
                    json!({"event":"connection","pane":2,"state":{"kind":"reconnecting"}}),
                    w,
                    cx,
                );
            });
            let pane = ws.read(cx).active().unwrap();
            pane.update(cx, |p, cx| {
                p.feed(b"\x1b[1;1H", cx);
                p.feed(format!("\x1b]7502;{RETRY_A};2;1;fixed\x07").as_bytes(), cx);
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        assert!(drain_inline().is_empty(), "must not fetch inline images while reconnecting");

        // Connecting triggers the deferred fetch; a transient failure recovers on the next connect.
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({"event":"connection","pane":2,"state":{"kind":"connected"}}),
                    w,
                    cx,
                );
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        assert_eq!(drain_inline(), vec![RETRY_A]);

        // Transient failure backs off automatically, then retries without needing a reconnect.
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({"event":"inlineImageFailed","pane":2,"id":RETRY_A,"retryable":true}),
                    w,
                    cx,
                );
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        assert!(drain_inline().is_empty(), "must wait for backoff before retrying");
        test.advance_clock(std::time::Duration::from_secs(1));
        test.run_until_parked();
        test.update_window(remote_window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
        test.run_until_parked();
        assert_eq!(drain_inline(), vec![RETRY_A]);

        // Reconnecting bypasses any remaining backoff and retries immediately.
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({"event":"inlineImageFailed","pane":2,"id":RETRY_A,"retryable":true}),
                    w,
                    cx,
                );
                s.event(
                    json!({"event":"connection","pane":2,"state":{"kind":"connected"}}),
                    w,
                    cx,
                );
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        assert_eq!(drain_inline(), vec![RETRY_A]);

        // A reset while Loading must NOT leave the image stuck in Loading.
        test.update_window(remote_window.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            let pane = ws.read(cx).active().unwrap();
            pane.update(cx, |p, cx| {
                p.reset(40, 8);
                p.grid_visible = true;
                p.feed(b"\x1b[1;1H", cx);
                p.feed(format!("\x1b]7502;{RETRY_A};2;1;fixed\x07").as_bytes(), cx);
                p.feed(b"\x1b[2;1H", cx);
                p.feed(format!("\x1b]7502;{RETRY_B};2;1;fixed\x07").as_bytes(), cx);
                p.feed(b"\x1b[3;1H", cx);
                p.feed(format!("\x1b]7502;{RETRY_C};2;1;fixed\x07").as_bytes(), cx);
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        // Concurrency cap limits initial simultaneous fetches to 2.
        let batch1 = drain_inline();
        assert_eq!(batch1, vec![RETRY_A, RETRY_B]);

        // Completing one fetch unlocks the 3rd queued image on the next draw.
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.service_event(
                    crate::service::ServiceEvent::InlineImage {
                        pane: 2,
                        id: RETRY_A.into(),
                        mime: "image/png".into(),
                        data: bytes::Bytes::copy_from_slice(preview.get_ref()),
                    },
                    w,
                    cx,
                );
                s.service_event(
                    crate::service::ServiceEvent::InlineImage {
                        pane: 2,
                        id: RETRY_B.into(),
                        mime: "image/png".into(),
                        data: bytes::Bytes::copy_from_slice(preview.get_ref()),
                    },
                    w,
                    cx,
                );
            });
        })?;
        test.run_until_parked();
        test.update_window(remote_window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
        test.run_until_parked();
        assert_eq!(drain_inline(), vec![RETRY_C]);
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.service_event(
                    crate::service::ServiceEvent::InlineImage {
                        pane: 2,
                        id: RETRY_C.into(),
                        mime: "image/png".into(),
                        data: bytes::Bytes::copy_from_slice(preview.get_ref()),
                    },
                    w,
                    cx,
                );
            });
        })?;
        test.run_until_parked();

        // Permanent failure (retryable: false) is not retried on reconnect.
        test.update_window(remote_window.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            let pane = ws.read(cx).active().unwrap();
            pane.update(cx, |p, cx| {
                p.feed(b"\x1b[4;1H", cx);
                p.feed(format!("\x1b]7502;{GONE};2;1;fixed\x07").as_bytes(), cx);
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        assert_eq!(drain_inline(), vec![GONE]);
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({"event":"inlineImageFailed","pane":2,"id":GONE,"retryable":false}),
                    w,
                    cx,
                );
                s.event(
                    json!({"event":"connection","pane":2,"state":{"kind":"connected"}}),
                    w,
                    cx,
                );
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        assert!(drain_inline().is_empty(), "permanent failure must not spin retries");
    }
    // Persistent "agent needs you" floating toasts: background alerts stack from
    // bottom-right, auto-dismiss on pane activation, open unopened sessions on click,
    // and honor configurable notification levels (defaulting to strongest Persistent).
    {
        use crate::alerts::{AlertManager, AlertPayload, AlertTarget};
        assert_eq!(Preferences::default().notifications, NotificationLevel::Persistent);

        // Ensure pane 2 is active and pane 1 is a connected background pane.
        let (p1_id, p1_key) = test.update_window(remote_window.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            ws.update(cx, |s, cx| {
                s.prefs.notifications = NotificationLevel::Persistent;
                s.event(
                    json!({"event":"connection","pane":1,"state":{"kind":"connected"}}),
                    w,
                    cx,
                );
                s.event(
                    json!({"event":"connection","pane":2,"state":{"kind":"connected"}}),
                    w,
                    cx,
                );
                let p1 = s.remote[&1];
                let p2 = s.remote[&2];
                s.select(p2, w, cx);
                let key = s.pane_alert_key(p1, cx);
                (p1, key)
            })
        })?;
        test.run_until_parked();

        // Background pane 1 asks for approval -> persistent floating toast opens.
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event":"activity",
                        "pane":1,
                        "activity":{"state":"waiting","blockedKind":"permission","detail":"Allow deploy?"}
                    }),
                    w,
                    cx,
                );
            });
        })?;
        test.run_until_parked();
        test.update(|cx| {
            assert_eq!(AlertManager::active_count(cx), 1);
            assert!(AlertManager::has_key(&p1_key, cx));
        });

        // A file saved from the same pane gets a separate, short-lived card.
        // Even with persistent agent alerts it expires without clearing the alert.
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                let path = home_dir().join("Downloads").join("Quarterly report (最终版).pdf");
                s.event(json!({"event":"fileSaved", "pane":1, "path":path}), w, cx);
            });
        })?;
        test.run_until_parked();
        let saved = test.update(|cx| {
            assert_eq!(AlertManager::active_count(cx), 2);
            cx.windows()
                .into_iter()
                .find(|w| w.downcast::<ToastWindowView>().is_some())
                .expect("floating save confirmation")
        });
        test.update_window(saved, |_, w, cx| w.draw(cx).clear(cx))?;
        if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
            test.advance_clock(ANIM_NORMAL);
            test.update_window(saved, |_, w, cx| w.draw(cx).clear(cx))?;
            test.capture_screenshot(saved)?.save(PathBuf::from(dir).join("file-saved.png"))?;
        }
        let grab = point(px(170.), px(40.));
        let delta = point(px(-80.), px(-16.));
        let saved_origin = test.update_window(saved, |_, w, _| w.bounds().origin)?;
        press_path(&mut test, saved, &[grab, grab + delta])?;
        assert_eq!(test.update_window(saved, |_, w, _| w.bounds().origin)?, saved_origin + delta);
        test.advance_clock(Duration::from_secs(8));
        test.run_until_parked();
        test.update(|cx| {
            assert_eq!(AlertManager::active_count(cx), 1);
            assert!(AlertManager::has_key(&p1_key, cx));
        });

        // Second alert for an unopened remote session stacks above the first.
        let unopened_key = r#"["https://example.com","first","machine","99999999-9999-4999-8999-999999999999"]"#;
        let unopened_target = AlertTarget::Session {
            session_key: unopened_key.into(),
            origin: "https://example.com".into(),
            target_id: "machine".into(),
            session_id: "99999999-9999-4999-8999-999999999999".into(),
            name: "Unopened agent".into(),
        };
        test.update(|cx| {
            AlertManager::notify(
                AlertPayload {
                    key: unopened_key.into(),
                    title: "Unopened agent needs you".into(),
                    subtitle: "dev-box · Finished turn".into(),
                    state: ActivityState::Attention,
                    target: unopened_target,
                    signature: "sse:finished:1".into(),
                },
                &Preferences::default(),
                cx,
            );
        });
        test.run_until_parked();
        test.update(|cx| {
            assert_eq!(AlertManager::active_count(cx), 2);
            assert!(AlertManager::has_key(unopened_key, cx));
        });

        // Activating pane 1 inside Outpost automatically dismisses pane 1's toast and reflows.
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                assert!(s.activate_pane_by_id(p1_id, w, cx));
            });
        })?;
        test.run_until_parked();
        test.update(|cx| {
            assert!(!AlertManager::has_key(&p1_key, cx));
            assert_eq!(AlertManager::active_count(cx), 1);
            assert!(AlertManager::has_key(unopened_key, cx));
        });

        // Drag the actual clickable card, then click it at its new location.
        let _ = std::iter::from_fn(|| commands.try_recv().ok()).count();
        let alert = test.update(|cx| {
            cx.windows().into_iter()
                .find(|w| w.downcast::<crate::alerts::AgentAlertView>().is_some())
                .expect("floating agent alert")
        });
        let origin = test.update_window(alert, |_, w, cx| {
            w.draw(cx).clear(cx);
            w.bounds().origin
        })?;
        press_path(&mut test, alert, &[grab, grab + delta])?;
        test.run_until_parked();
        test.update(|cx| assert!(AlertManager::has_key(unopened_key, cx)));
        test.update_window(alert, |_, w, cx| {
            assert_eq!(w.bounds().origin, origin + delta);
            w.draw(cx).clear(cx);
        })?;
        assert!(!std::iter::from_fn(|| commands.try_recv().ok()).any(|c| c["op"] == "openSession"));
        press_path(&mut test, alert, &[grab])?;
        test.run_until_parked();
        let opened_cmd = std::iter::from_fn(|| commands.try_recv().ok())
            .find(|c| c["op"] == "openSession")
            .expect("clicking an unopened session alert must emit openSession");
        assert_eq!(opened_cmd["sessionId"], "99999999-9999-4999-8999-999999999999");
        assert_eq!(opened_cmd["origin"], "https://example.com");
        assert_eq!(opened_cmd["targetId"], "machine");

        // Transient level auto-dismisses after 8 seconds.
        test.update(|cx| {
            AlertManager::notify(
                AlertPayload {
                    key: "transient-test".into(),
                    title: "Temp agent needs you".into(),
                    subtitle: "Waiting for you".into(),
                    state: ActivityState::Attention,
                    target: AlertTarget::Preview,
                    signature: "transient:1".into(),
                },
                &Preferences {
                    notifications: NotificationLevel::Transient,
                    sound: false,
                    ..Default::default()
                },
                cx,
            );
        });
        test.run_until_parked();
        test.update(|cx| assert!(AlertManager::has_key("transient-test", cx)));
        test.advance_clock(std::time::Duration::from_secs(8));
        test.run_until_parked();
        test.update(|cx| assert!(!AlertManager::has_key("transient-test", cx)));

        // Switching to Quiet/Off dismisses open toasts and suppresses new floating windows.
        test.update_window(remote_window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.prefs.notifications = NotificationLevel::Quiet;
                s.apply_preferences(cx);
                s.event(
                    json!({"event":"activity","pane":1,"activity":{"state":"idle"}}),
                    w,
                    cx,
                );
                s.event(
                    json!({"event":"connection","pane":1,"state":{"kind":"connecting"}}),
                    w,
                    cx,
                );
                // Restore pane 2 active and Persistent default for subsequent assertions.
                let p2 = s.remote[&2];
                s.select(p2, w, cx);
                s.prefs.notifications = NotificationLevel::Persistent;
            });
        })?;
        test.run_until_parked();
        test.update(|cx| assert_eq!(AlertManager::active_count(cx), 0));

        // Strong `alert_user` notifications: punch through Quiet/Off, stay persistent until
        // dismissed, honor the dedicated `strong_notifications` toggle, deduplicate by ID,
        // and place `incident` at Center while `approval` anchors at TopCenter.
        {
            use crate::alerts::{StrongAlertPayload, StrongAlertView};
            use outpost_protocol::activity::UrgentAlertStyle;

            let quiet_prefs = Preferences {
                notifications: NotificationLevel::Off,
                strong_notifications: true,
                sound: false,
                ..Default::default()
            };
            test.update(|cx| {
                AlertManager::notify_strong(
                    StrongAlertPayload {
                        id: "urgent-approval-1".into(),
                        style: UrgentAlertStyle::Approval,
                        badge: Some("NPM PUBLISH".into()),
                        title: "Approve npm publish".into(),
                        message: "Short-lived publish link expires in 3 minutes.".into(),
                        metadata: Some("dev-box · release".into()),
                        url: Some("https://www.npmjs.com/auth/approve".into()),
                        action_label: Some("Approve now".into()),
                        target: AlertTarget::Preview,
                    },
                    &quiet_prefs,
                    cx,
                );
                AlertManager::notify_strong(
                    StrongAlertPayload {
                        id: "urgent-incident-1".into(),
                        style: UrgentAlertStyle::Incident,
                        badge: None,
                        title: "Production DB locked".into(),
                        message: "Exclusive table lock detected on live cluster.".into(),
                        metadata: Some("prod-box · db".into()),
                        url: None,
                        action_label: None,
                        target: AlertTarget::Session {
                            session_key: unopened_key.into(),
                            origin: "https://example.com".into(),
                            target_id: "machine".into(),
                            session_id: "99999999-9999-4999-8999-999999999999".into(),
                            name: "db".into(),
                        },
                    },
                    &quiet_prefs,
                    cx,
                );
                // Duplicate non-preview ID is ignored.
                AlertManager::notify_strong(
                    StrongAlertPayload {
                        id: "urgent-incident-1".into(),
                        style: UrgentAlertStyle::Incident,
                        badge: None,
                        title: "Duplicate".into(),
                        message: "Should not open a second window.".into(),
                        metadata: None,
                        url: None,
                        action_label: None,
                        target: AlertTarget::Session {
                            session_key: unopened_key.into(),
                            origin: "https://example.com".into(),
                            target_id: "machine".into(),
                            session_id: "99999999-9999-4999-8999-999999999999".into(),
                            name: "db".into(),
                        },
                    },
                    &quiet_prefs,
                    cx,
                );
            });
            test.run_until_parked();
            test.update(|cx| assert_eq!(AlertManager::urgent_active_count(cx), 2));

            // Draw both StrongAlertView windows and confirm persistence beyond 8 seconds.
            let urgent_windows: Vec<_> = test.update(|cx| {
                cx.windows()
                    .into_iter()
                    .filter(|w| w.downcast::<StrongAlertView>().is_some())
                    .collect()
            });
            assert_eq!(urgent_windows.len(), 2);
            for w in &urgent_windows {
                test.update_window(*w, |_, win, cx| win.draw(cx).clear(cx))?;
            }
            test.advance_clock(Duration::from_secs(15));
            test.run_until_parked();
            test.update(|cx| assert_eq!(AlertManager::urgent_active_count(cx), 2));

            // Setting regular NotificationLevel to Quiet keeps strong alerts open, while
            // toggling `strong_notifications` off dismisses them and suppresses new ones.
            test.update_window(remote_window.into(), |root, _, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.prefs.notifications = NotificationLevel::Quiet;
                    s.prefs.strong_notifications = true;
                    s.apply_preferences(cx);
                });
            })?;
            test.run_until_parked();
            test.update(|cx| assert_eq!(AlertManager::urgent_active_count(cx), 2));

            test.update_window(remote_window.into(), |root, _, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.prefs.strong_notifications = false;
                    s.apply_preferences(cx);
                    s.prefs.notifications = NotificationLevel::Persistent;
                    s.prefs.strong_notifications = true;
                });
            })?;
            test.run_until_parked();
            test.update(|cx| assert_eq!(AlertManager::urgent_active_count(cx), 0));

            let disabled_prefs = Preferences {
                strong_notifications: false,
                sound: false,
                ..Default::default()
            };
            test.update(|cx| {
                AlertManager::notify_strong(
                    StrongAlertPayload {
                        id: "urgent-suppressed-1".into(),
                        style: UrgentAlertStyle::Warning,
                        badge: None,
                        title: "Suppressed".into(),
                        message: "Must not open when strong_notifications is false.".into(),
                        metadata: None,
                        url: None,
                        action_label: None,
                        target: AlertTarget::Session {
                            session_key: unopened_key.into(),
                            origin: "https://example.com".into(),
                            target_id: "machine".into(),
                            session_id: "99999999-9999-4999-8999-999999999999".into(),
                            name: "db".into(),
                        },
                    },
                    &disabled_prefs,
                    cx,
                );
            });
            test.run_until_parked();
            test.update(|cx| assert_eq!(AlertManager::urgent_active_count(cx), 0));
        }
    }
    // A publication on a background tab must refresh that pane while Files is closed.
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        ws.update(cx, |s, cx| {
            s.event(
                json!({"event":"connection","pane":2,"state":{"kind":"connected"}}),
                w,
                cx,
            );
            s.event(json!({"event":"filesChanged","pane":1}), w, cx);
            s.event(
                json!({"event":"files","pane":1,"files":[{"id":"fixture"}]}),
                w,
                cx,
            );
            assert_eq!(items(&s.panes[&s.remote[&1]].read(cx).files).len(), 1);
            assert!(s.active().unwrap().read(cx).files.is_null());

            // Verify animated tab activity badge states and status labels across lifecycle events.
            let p1 = s.remote[&1];
            let p2 = s.remote[&2];
            assert_eq!(
                panes::pane_activity_state(s.panes[&p1].read(cx)),
                Some(ActivityState::Pending)
            );
            assert_eq!(
                panes::pane_status_label(s.panes[&p1].read(cx)),
                "Connecting…"
            );
            assert_eq!(
                panes::pane_activity_state(s.panes[&p2].read(cx)),
                Some(ActivityState::Ready)
            );
            assert_eq!(
                panes::pane_status_label(s.panes[&p2].read(cx)),
                "Connected"
            );
            for (activity, expected, label) in [
                (
                    json!({"state":"working"}),
                    ActivityState::Working,
                    "Connected · Working",
                ),
                (
                    json!({"state":"working","progress":42}),
                    ActivityState::Working,
                    "Connected · Working · 42%",
                ),
                (
                    json!({"state":"waiting","blockedKind":"permission","detail":"Allow cargo test?"}),
                    ActivityState::Attention,
                    "Connected · Needs approval · Allow cargo test?",
                ),
                (
                    json!({"state":"waiting","blockedKind":"question"}),
                    ActivityState::Attention,
                    "Connected · Waiting for answer",
                ),
                (
                    json!({"state":"waiting","blockedKind":"auth"}),
                    ActivityState::Attention,
                    "Connected · Needs sign-in",
                ),
                (
                    json!({"state":"waiting","detail":"Approval requested"}),
                    ActivityState::Attention,
                    "Connected · Waiting for you · Approval requested",
                ),
                (
                    json!({"state":"finished"}),
                    ActivityState::Attention,
                    "Connected · Needs you",
                ),
                (
                    json!({"state":"error"}),
                    ActivityState::Error,
                    "Connected · Error",
                ),
                (
                    json!({"state":"idle"}),
                    ActivityState::Idle,
                    "Connected · Idle",
                ),
                (
                    json!({"state":"unknown"}),
                    ActivityState::Unknown,
                    "Connected · Unknown",
                ),
            ] {
                s.event(
                    json!({"event":"activity","pane":2,"activity":activity}),
                    w,
                    cx,
                );
                assert_eq!(
                    panes::pane_activity_state(s.panes[&p2].read(cx)),
                    Some(expected)
                );
                assert_eq!(panes::pane_status_label(s.panes[&p2].read(cx)), label);
            }
            // Terminal bell elevates an idle pane to Attention until cleared.
            s.panes[&p2].update(cx, |p, _| p.bell = true);
            assert_eq!(
                panes::pane_activity_state(s.panes[&p2].read(cx)),
                Some(ActivityState::Attention)
            );
            assert!(panes::pane_status_label(s.panes[&p2].read(cx)).contains("Bell rang"));
            s.panes[&p2].update(cx, |p, _| p.bell = false);
            // Disconnecting clears stale activity metadata.
            s.event(
                json!({"event":"connection","pane":2,"state":{"kind":"reconnecting","message":"Retrying"}}),
                w,
                cx,
            );
            assert_eq!(
                panes::pane_activity_state(s.panes[&p2].read(cx)),
                Some(ActivityState::Pending)
            );
            assert_eq!(
                panes::pane_status_label(s.panes[&p2].read(cx)),
                "Reconnecting… · Retrying"
            );
            s.event(
                json!({"event":"connection","pane":2,"state":{"kind":"closed"}}),
                w,
                cx,
            );
            assert_eq!(s.panes[&p2].read(cx).status, "Disconnected");
            s.event(
                json!({"event":"connection","pane":2,"state":{"kind":"closed","message":"Session ended"}}),
                w,
                cx,
            );
            assert_eq!(
                panes::pane_activity_state(s.panes[&p2].read(cx)),
                Some(ActivityState::Disconnected)
            );
        });
        // Render the full-pane blurred error overlay before restoring the connection.
        w.draw(cx).clear(cx);
        ws.update(cx, |s, cx| {
            // Restore pane 2 to connected + working for the remaining workspace assertions.
            s.event(
                json!({"event":"connection","pane":2,"state":{"kind":"connected"}}),
                w,
                cx,
            );
            s.event(
                json!({"event":"activity","pane":2,"activity":{"state":"working"}}),
                w,
                cx,
            );
        });
        w.draw(cx).clear(cx);
    })?;
    let lists: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter(|c| c["op"] == "files")
        .map(|c| c["pane"].as_u64().unwrap())
        .collect();
    assert_eq!(lists, [2, 1, 2]);
    let screenshot = include_bytes!("../../../public/favicon-32x32.png");
    test.update_window(remote_window.into(), |root, w, cx| {
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, screenshot.to_vec());
        cx.write_to_clipboard(ClipboardItem::new_image(&image));
        let pane = root
            .downcast::<Workspace>()
            .unwrap()
            .read(cx)
            .active()
            .unwrap();
        pane.update(cx, |p, cx| {
            let paste = if cfg!(target_os = "macos") {
                "cmd-v"
            } else {
                "ctrl-shift-v"
            };
            p.key_for_test(paste, w, cx);
            p.key_for_test("ctrl-v", w, cx);
            p.paste_image_path(cx);
        });
    })?;
    for mode in ["attachment", "attachment", "path"] {
        let command = commands.try_recv()?;
        assert_eq!(command["op"], "image");
        assert_eq!(command["pane"], 2);
        assert_eq!(command["mime"], "image/png");
        assert_eq!(command["mode"], mode);
        assert_eq!(
            STANDARD.decode(command["data"].as_str().unwrap())?,
            screenshot
        );
    }
    assert!(commands.try_recv().is_err());

    // Larger images go through the background encoder before the bridge sees them.
    test.update_window(remote_window.into(), |root, _, cx| {
        let mut large = screenshot.to_vec();
        large.resize(2 << 20, 0);
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, large);
        cx.write_to_clipboard(ClipboardItem::new_image(&image));
        let pane = root.downcast::<Workspace>().unwrap().read(cx).active().unwrap();
        pane.update(cx, |p, cx| p.paste_image_path(cx));
        assert!(commands.try_recv().is_err());
    })?;
    test.run_until_parked();
    let compressed = commands.try_recv()?;
    assert_eq!(compressed["op"], "image");
    assert_eq!(compressed["mode"], "path");
    assert_eq!(compressed["mime"], "image/webp");
    let bytes = STANDARD.decode(compressed["data"].as_str().unwrap())?;
    assert_eq!(image::load_from_memory(&bytes)?.to_rgba8(), image::load_from_memory(screenshot)?.to_rgba8());

    // Exercise clipboard copy/paste shortcuts, bracketed paste normalization,
    // left-to-right & right-to-left copy-on-select, and right-click context menu in mouse mode.
    test.update_window(remote_window.into(), |root, w, cx| {
        let pane = root
            .downcast::<Workspace>()
            .unwrap()
            .read(cx)
            .active()
            .unwrap();
        pane.update(cx, |p, cx| {
            p.reset(40, 8);
            p.connection = ConnectionState::Connected;
            p.grid_visible = true;
            p.feed(b"\x1b[?2004hhello world\r\nsecond line", cx);
        });
        w.draw(cx).clear(cx);
    })?;
    test.run_until_parked();
    // Drain any resize commands triggered by drawing remote_window.
    while commands.try_recv().is_ok() {}
    #[cfg(not(target_os = "macos"))]
    {
        test.update_window(remote_window.into(), |root, w, cx| {
            let pane = root
                .downcast::<Workspace>()
                .unwrap()
                .read(cx)
                .active()
                .unwrap();
            // Ctrl+V with text pastes using bracketed paste and \r line endings.
            cx.write_to_clipboard(ClipboardItem::new_string("line1\r\nline2\x1b[201~".into()));
            pane.update(cx, |p, cx| {
                p.key_for_test("ctrl-v", w, cx);
                p.key_for_test("shift-insert", w, cx);
            });
            // Ctrl+V with image in remote terminal uploads an attachment.
            let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, screenshot.to_vec());
            cx.write_to_clipboard(ClipboardItem::new_image(&image));
            pane.update(cx, |p, cx| p.key_for_test("ctrl-v", w, cx));
        })?;
        for _ in 0..2 {
            let cmd = commands.try_recv()?;
            assert_eq!(cmd["op"], "input");
            assert_eq!(
                STANDARD.decode(cmd["data"].as_str().unwrap())?,
                b"\x1b[200~line1\rline2[201~\x1b[201~"
            );
        }
        let img_cmd = commands.try_recv()?;
        assert_eq!(img_cmd["op"], "image");
        assert_eq!(img_cmd["mode"], "attachment");
        assert!(commands.try_recv().is_err());

        // Ctrl+C with selection copies and clears selection without sending \x03;
        // a second Ctrl+C (with no selection) sends \x03.
        test.update_window(remote_window.into(), |root, w, cx| {
            let pane = root
                .downcast::<Workspace>()
                .unwrap()
                .read(cx)
                .active()
                .unwrap();
            pane.update(cx, |p, cx| {
                p.find("hello", true, cx);
                assert_eq!(p.extend_search_selection(true, cx).as_deref(), Some("hello"));
                p.clear_search(cx);
                assert_eq!(p.selected_string().as_deref(), Some("hello"));
                p.key_for_test("ctrl-c", w, cx);
                assert!(!p.has_selection());
                p.key_for_test("ctrl-c", w, cx);
            });
            assert_eq!(
                cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
                Some("hello")
            );
        })?;
        let sigint = commands.try_recv()?;
        assert_eq!(sigint["op"], "input");
        assert_eq!(STANDARD.decode(sigint["data"].as_str().unwrap())?, b"\x03");
        assert!(commands.try_recv().is_err());
    }
    // Mouse drag selection (left-to-right and right-to-left) auto-copies exact cells on release,
    // and right-click opens the floating context menu even when MOUSE_MODE is enabled.
    let (row0_col0_left, row0_col4_right, row0_col6_left, row0_col10_right) =
        test.update_window(remote_window.into(), |root, _, cx| {
            let pane = root
                .downcast::<Workspace>()
                .unwrap()
                .read(cx)
                .active()
                .unwrap();
            let p = pane.read(cx);
            let origin = p.bounds_for_test().origin;
            let cell = p.cell_for_test();
            (
                origin + point(cell.width * 0.1, cell.height * 0.5),
                origin + point(cell.width * 4.9, cell.height * 0.5),
                origin + point(cell.width * 6.1, cell.height * 0.5),
                origin + point(cell.width * 10.9, cell.height * 0.5),
            )
        })?;
    test.update_window(remote_window.into(), |_, w, cx| {
        // Drag left-to-right across "hello" (cols 0..=4)
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: row0_col0_left,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: row0_col4_right,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
            cx,
        );
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: row0_col4_right,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("hello")
        );
        // Drag right-to-left across "world" (cols 10..=6) — must not drop start or end chars!
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: row0_col10_right,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: row0_col6_left,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
            cx,
        );
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: row0_col6_left,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("world")
        );
    })?;
    // Enable SGR mouse mode; right-click must open the GPUI PopupMenu, preserve selection,
    // and never send a mouse event to the remote application.
    let draw_remote = |test: &mut HeadlessAppContext| {
        test.run_until_parked();
        test.update_window(remote_window.into(), |_, w, cx| {
            w.draw(cx).clear(cx);
        })
        .unwrap();
        test.run_until_parked();
    };
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        let pane = ws.read(cx).active().unwrap();
        pane.update(cx, |p, cx| p.feed(b"\x1b[?1000h\x1b[?1006h", cx));
        w.draw(cx).clear(cx);
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: row0_col6_left,
                button: MouseButton::Right,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    })?;
    draw_remote(&mut test);
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        let pane = ws.read(cx).active().unwrap();
        assert!(matches!(ws.read(cx).overlay, Some(OverlayMenu::Context(..))));
        assert!(ws.read(cx).page == Page::Terminal);
        assert_eq!(pane.read(cx).selected_string().as_deref(), Some("world"));
        w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
    })?;
    draw_remote(&mut test);
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        let pane = ws.read(cx).active().unwrap();
        assert!(ws.read(cx).overlay.is_none());
        assert!(pane.read(cx).focus.is_focused(w));
    })?;
    let leaked_input: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter(|c| c["op"] == "input")
        .collect();
    assert!(
        leaked_input.is_empty(),
        "right-click in mouse mode must not send terminal input: {leaked_input:?}"
    );

    // The session files button floats over the terminal: in mouse mode, a click on it
    // opens the files list, and the program in the terminal gets neither press nor release.
    let files_button = test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        let pane = ws.read(cx).active().unwrap();
        pane.update(cx, |p, _| {
            p.files = json!([{"id":"f1","name":"notes.txt","size":12,"mediaType":"text/plain","createdAt":"2026-11-30T05:04:00.000Z","source":"published"}]);
        });
        w.draw(cx).clear(cx);
        let p = pane.read(cx);
        let bounds = p.bounds_for_test();
        point(bounds.right() - px(36.), bounds.top() + px(12.))
    })?;
    draw_remote(&mut test);
    let _ = std::iter::from_fn(|| commands.try_recv().ok()).count();
    test.update_window(remote_window.into(), |_, w, cx| {
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: files_button,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: files_button,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
    })?;
    draw_remote(&mut test);
    test.update_window(remote_window.into(), |root, _, cx| {
        let ws = root.downcast::<Workspace>().unwrap().read(cx);
        assert!(
            matches!(ws.overlay, Some(OverlayMenu::Files(_))),
            "the click reached the files button"
        );
    })?;
    let leaked: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter(|c| c["op"] == "input")
        .collect();
    assert!(leaked.is_empty(), "a click on the files button reached the terminal: {leaked:?}");
    test.update_window(remote_window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| s.show(Page::Terminal, w, cx));
    })?;
    draw_remote(&mut test);
    // The button can be dragged out of the way of what the program draws there. A drag
    // moves it without opening the files or reaching the terminal; it stays inside the
    // terminal however far the pointer goes; a press without moving still opens it.
    let (button, area) = test.update_window(remote_window.into(), |root, _, cx| {
        let pane = root.downcast::<Workspace>().unwrap().read(cx).active().unwrap();
        let p = pane.read(cx);
        (p.file_previews.badge.bounds().expect("the button is drawn"), p.grid_bounds())
    })?;
    let press = |test: &mut HeadlessAppContext, path: &[Point<Pixels>]| -> anyhow::Result<()> {
        press_path(test, remote_window.into(), path)?;
        test.run_until_parked();
        test.update_window(remote_window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
        Ok(())
    };
    let start = button.center();
    press(&mut test, &[start, start + point(px(-40.), px(10.)), start + point(px(-120.), px(60.))])?;
    let moved = test.update_window(remote_window.into(), |root, _, cx| {
        let ws = root.downcast::<Workspace>().unwrap().read(cx);
        assert!(ws.overlay.is_none(), "a drag does not open the files");
        let pane = ws.active().unwrap();
        pane.read(cx).file_previews.badge.bounds().unwrap()
    })?;
    assert_eq!(moved.origin - button.origin, point(px(-120.), px(60.)));
    let leaked: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter(|c| c["op"] == "input")
        .collect();
    assert!(leaked.is_empty(), "dragging the files button reached the terminal: {leaked:?}");
    // Far past the terminal's bottom-left corner: the button stops at its edges.
    let far = moved.center() + point(px(-5000.), px(5000.));
    press(&mut test, &[moved.center(), moved.center() + point(px(-10.), px(10.)), far])?;
    let clamped = test.update_window(remote_window.into(), |root, _, cx| {
        let pane = root.downcast::<Workspace>().unwrap().read(cx).active().unwrap();
        pane.read(cx).file_previews.badge.bounds().unwrap()
    })?;
    assert_eq!(clamped.left(), area.left());
    assert_eq!(clamped.bottom(), area.bottom());
    // A press that does not move opens the files where the button now is.
    press(&mut test, &[clamped.center()])?;
    test.update_window(remote_window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            assert!(matches!(s.overlay, Some(OverlayMenu::Files(_))));
            s.show(Page::Terminal, w, cx);
            if let Some(pane) = s.active() {
                pane.update(cx, |p, _| p.files = Value::Null);
            }
        });
    })?;
    draw_remote(&mut test);

    // Re-open the context menu, press Down + Enter to invoke Copy, and verify clipboard & focus.
    test.update_window(remote_window.into(), |_, w, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: row0_col6_left,
                button: MouseButton::Right,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    })?;
    draw_remote(&mut test);
    test.update_window(remote_window.into(), |_, w, cx| {
        w.dispatch_keystroke(Keystroke::parse("down").unwrap(), cx);
        let enter = Keystroke::parse("enter").unwrap();
        w.dispatch_keystroke(enter.clone(), cx);
        w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
    })?;
    draw_remote(&mut test);
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        let pane = ws.read(cx).active().unwrap();
        assert!(ws.read(cx).overlay.is_none());
        assert!(pane.read(cx).focus.is_focused(w));
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("world")
        );
    })?;

    // OSC 52 from an inactive background pane must not clobber the clipboard; it queues
    // pending_copy for explicit Copy. OSC 52 from the active pane copies immediately.
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        ws.update(cx, |s, cx| {
            let bg = s.panes[&s.remote[&1]].clone();
            let fg = s.active().unwrap();
            cx.write_to_clipboard(ClipboardItem::new_string("keep-me".into()));
            bg.update(cx, |p, cx| {
                p.restoring = false;
                let osc52 = format!("\x1b]52;c;{}\x07", STANDARD.encode("from-bg"));
                p.feed(osc52.as_bytes(), cx);
                assert!(p.can_copy());
            });
            assert_eq!(
                cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
                Some("keep-me")
            );
            bg.update(cx, |p, cx| {
                assert!(p.copy(cx));
                assert!(!p.can_copy());
            });
            assert_eq!(
                cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
                Some("from-bg")
            );
            fg.update(cx, |p, cx| {
                let osc52 = format!("\x1b]52;c;{}\x07", STANDARD.encode("from-fg"));
                p.feed(osc52.as_bytes(), cx);
            });
            assert_eq!(
                cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
                Some("from-fg")
            );

            // Sticky upload toast stays until notice or error arrives for that pane.
            let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, screenshot.to_vec());
            cx.write_to_clipboard(ClipboardItem::new_image(&image));
            fg.update(cx, |p, cx| p.paste_clipboard(cx));
            s.event(
                json!({"event":"notice","pane":2,"message":"Image attached"}),
                w,
                cx,
            );
            let toast = s.toast.as_ref().expect("notice toast");
            assert_eq!(toast.message, "Image attached");
            assert!(!toast.sticky);

            fg.update(cx, |p, cx| p.paste_clipboard(cx));
            s.show_toast(Some(s.remote[&2]), "Uploading image…".into(), true, cx);
            s.event(
                json!({"event":"error","pane":2,"message":"Upload failed"}),
                w,
                cx,
            );
            assert!(s.toast.is_none(), "error must clear sticky upload toast");
            s.message.clear();
        });
    })?;

    // Status overlay card must wrap long messages strictly inside its 20px padding without
    // overflowing horizontally, while still shrink-wrapping snugly around short messages.
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        let fg = ws.read(cx).active().unwrap();
        let prev_conn = fg.read(cx).connection;
        fg.update(cx, |p, _| {
            p.connection = ConnectionState::Closed;
            p.status =
                "The coding tool exited. Connect again to start it in the same conversation."
                    .into();
        });
        ws.read(cx).status_overlay_bounds.lock().unwrap().clear();
        w.draw(cx).clear(cx);
        let bounds = ws.read(cx).status_overlay_bounds.lock().unwrap().clone();
        let card = bounds["card"];
        let msg_row = bounds["row"];
        let text_box = bounds["text"];
        assert!(
            card.size.width <= px(420.5),
            "long status card must respect 420px max width: card={card:?}, row={msg_row:?}, text={text_box:?}"
        );
        assert!(
            msg_row.left() >= card.left() + px(19.) && msg_row.right() <= card.right() - px(19.),
            "status row must stay inside card padding: card={card:?}, row={msg_row:?}, text={text_box:?}"
        );
        assert!(
            text_box.left() >= card.left() + px(19.) && text_box.right() <= card.right() - px(19.),
            "status text must stay inside card padding: card={card:?}, row={msg_row:?}, text={text_box:?}"
        );
        assert!(
            text_box.size.height > px(24.),
            "long status text must wrap onto multiple lines: card={card:?}, row={msg_row:?}, text={text_box:?}"
        );

        fg.update(cx, |p, _| {
            p.connection = ConnectionState::Reconnecting;
            p.status = "Reconnecting...".into();
        });
        ws.read(cx).status_overlay_bounds.lock().unwrap().clear();
        w.draw(cx).clear(cx);
        let bounds = ws.read(cx).status_overlay_bounds.lock().unwrap().clone();
        let card = bounds["card"];
        let msg_row = bounds["row"];
        let text_box = bounds["text"];
        assert!(
            card.size.width < px(260.),
            "short status card must shrink-wrap snugly: card={card:?}, row={msg_row:?}, text={text_box:?}"
        );
        assert!(
            msg_row.left() >= card.left() + px(19.) && msg_row.right() <= card.right() - px(19.),
            "short status row must stay inside card padding: card={card:?}, row={msg_row:?}, text={text_box:?}"
        );
        assert!(
            text_box.right() <= card.right() - px(19.),
            "short status text must stay inside card padding: card={card:?}, row={msg_row:?}, text={text_box:?}"
        );

        fg.update(cx, |p, _| {
            p.connection = prev_conn;
            p.status.clear();
        });
    })?;

    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        ws.update(cx, |s, cx| {
            let fg = s.active().unwrap();

            // Session picker (Choose & Switch) deduplicates open remote sessions, cleans up
            // repeated "name · name" titles, supports Up/Down + Enter + Escape, and creates via
            // a single New session action.
            assert_eq!(
                picker::split_session_title("gpui-enhancement · gpui-enhancement"),
                ("gpui-enhancement", None)
            );
            assert_eq!(
                picker::split_session_title("test · Build box"),
                ("test", Some("Build box"))
            );
            assert_eq!(
                picker::display_server("https://outpost.example.net/"),
                "outpost.example.net"
            );
            fg.update(cx, |p, _| {
                p.title = "test".into();
                p.server = Some("https://outpost.example.net".into());
                p.session_key = Some("sess-open".into());
            });
            s.accounts = json!({
                "accounts": [
                    {"origin": "https://outpost.example.net", "account": {"id": "a1"}, "canCreate": true},
                    {"origin": "http://localhost:6620", "account": {"id": "a2"}, "canCreate": true}
                ],
                "sessions": [
                    {"id": "sess-open", "title": "test · Build box", "server": "https://outpost.example.net", "detail": "claude · /work · running", "tool": "claude"},
                    {"id": "sess-other", "title": "gpui-enhancement · gpui-enhancement", "server": "http://localhost:6620", "detail": "antigravity · /repo · running", "tool": "antigravity"}
                ]
            });
            s.show(Page::Choose, w, cx);
            // Open remote pane 2 ("sess-open") is deduplicated into the single catalogue row;
            // open pane 1 ("test" on example.com, not in catalogue) stays reachable as fallback.
            let choose_items = s.picker_items(cx);
            assert_eq!(choose_items.len(), 3);
            assert!(matches!(
                &choose_items[0],
                picker::PickerItem::RemoteSession { id, open_pane, name, machine, .. }
                    if id == "sess-open" && open_pane.is_some() && name == "test" && machine.as_deref() == Some("Build box")
            ));
            assert!(matches!(
                &choose_items[1],
                picker::PickerItem::RemoteSession { id, open_pane, name, machine, .. }
                    if id == "sess-other" && open_pane.is_none() && name == "gpui-enhancement" && machine.is_none()
            ));
            s.step_picker(1, cx);
            assert_eq!(s.picker.index, 1);
            s.step_picker(-1, cx);
            assert_eq!(s.picker.index, 0);
        });
    })?;
    draw_remote(&mut test);
    if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
        test.capture_screenshot(remote_window.into())?
            .save(PathBuf::from(&dir).join("choose-session.png"))?;
    }
    // Pressing real Enter while the picker search Input is focused must submit via InputEvent::Submit
    // and activate the highlighted session (returning to Page::Terminal).
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        assert!(ws.read(cx).page == Page::Choose);
        assert!(
            ws.read(cx)
                .picker
                .query
                .read(cx)
                .focus_handle(cx)
                .is_focused(w)
        );
        w.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
    })?;
    test.run_until_parked();
    test.update_window(remote_window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        ws.update(cx, |s, cx| {
            assert!(
                s.page == Page::Terminal,
                "pressing Enter in the session picker search input must connect/select the highlighted row"
            );

            // Verify iTerm2-style floating Find overlay: live search, modes, navigation, Tab selection, and Esc dismiss.
            let find_pane = s.active().unwrap();
            find_pane.update(cx, |p, cx| {
                p.reset(60, 12);
                p.feed(
                    b"alpha beta Alpha\r\nalphabet https://example.com/path done\r\n",
                    cx,
                );
                p.grid_visible = true;
            });
            s.open_find(w, cx);
            assert!(s.page == Page::Terminal);
            assert!(s.find.open);
            assert!(s.find.query.read(cx).focus_handle(cx).is_focused(w));

            // Incremental live search defaults to case-insensitive and anchors on the most recent match.
            s.find
                .query
                .update(cx, |input, cx| input.set_value("alpha", cx));
            s.sync_find(false, cx);
            let status = find_pane.read(cx).search_status();
            assert_eq!(status.total, 3);
            assert_eq!(status.active, Some(2));
            assert_eq!(
                find_pane
                    .update(cx, |p, _| p.active_match_text())
                    .as_deref(),
                Some("alpha")
            );

            // Stepping next wraps 3 -> 1, stepping previous returns to 3.
            s.step_find(true, cx);
            assert_eq!(find_pane.read(cx).search_status().active, Some(0));
            s.step_find(false, cx);
            assert_eq!(find_pane.read(cx).search_status().active, Some(2));

            // Toggle Match case: excludes "Alpha" (matches only lowercase "alpha" in "alpha" and "alphabet").
            s.toggle_find_case(w, cx);
            assert!(s.find.options.case_sensitive);
            assert_eq!(find_pane.read(cx).search_status().total, 2);

            // Toggle Whole word: excludes "alphabet" (matches only standalone lowercase "alpha").
            s.toggle_find_whole_word(w, cx);
            assert!(s.find.options.whole_word);
            assert_eq!(find_pane.read(cx).search_status().total, 1);

            // Reset case & whole word, enable regex and verify both invalid and valid patterns.
            s.toggle_find_case(w, cx);
            s.toggle_find_whole_word(w, cx);
            s.toggle_find_regex(w, cx);
            assert!(s.find.options.regex);
            s.find
                .query
                .update(cx, |input, cx| input.set_value("[unterminated", cx));
            s.sync_find(false, cx);
            assert!(find_pane.read(cx).search_status().invalid_regex);
            assert_eq!(find_pane.read(cx).search_status().total, 0);

            s.find
                .query
                .update(cx, |input, cx| input.set_value("https://[^ ]+", cx));
            s.sync_find(false, cx);
            assert!(!find_pane.read(cx).search_status().invalid_regex);
            assert_eq!(find_pane.read(cx).search_status().total, 1);

            // Tab while searching selects & copies the active match, and a second Tab extends to the next word.
            s.extend_find_selection(true, cx);
            assert_eq!(
                find_pane.read(cx).selected_string().as_deref(),
                Some("https://example.com/path")
            );
            s.extend_find_selection(true, cx);
            assert_eq!(
                find_pane.read(cx).selected_string().as_deref(),
                Some("https://example.com/path done")
            );

            // Live PTY output marks search dirty and refreshes match count cleanly.
            s.toggle_find_regex(w, cx);
            s.find
                .query
                .update(cx, |input, cx| input.set_value("beta", cx));
            s.sync_find(false, cx);
            assert_eq!(find_pane.read(cx).search_status().total, 1);
            find_pane.update(cx, |p, cx| {
                p.feed(b"another beta line\r\n", cx);
                assert!(p.refresh_search_if_dirty());
            });
            assert_eq!(find_pane.read(cx).search_status().total, 2);

            // Closing Find clears highlights, restores terminal focus, and remembers the last query.
            s.close_find(w, cx);
            assert!(!s.find.open);
            assert_eq!(find_pane.read(cx).search_status().total, 0);
            assert!(find_pane.read(cx).focus.is_focused(w));
            assert_eq!(s.find.query.read(cx).value(), "beta");
            assert!(s.page == Page::Terminal);

            // Verify Write-a-message shortcut reaches Page::Compose on all platforms.
            let compose_key = if cfg!(target_os = "macos") {
                "cmd-enter"
            } else {
                "ctrl-shift-enter"
            };
            s.shortcuts(
                &KeyDownEvent {
                    keystroke: Keystroke::parse(compose_key).unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                },
                w,
                cx,
            );
            assert!(s.page == Page::Compose);
            s.dismiss_page(w, cx);
            assert!(s.page == Page::Terminal);

            // Verify Reload shortcut cleanly resets transient pane state and reconnects.
            let reload_pane = s.active().unwrap();
            reload_pane.update(cx, |p, _| {
                p.connection = ConnectionState::Closed;
                p.status = "This connection expired.".into();
                p.sending = true;
                p.waiting = 3;
                p.activity = "working".into();
                p.files = json!([{"id": "stale"}]);
            });
            let reload_key = if cfg!(target_os = "macos") {
                "cmd-r"
            } else {
                "ctrl-shift-r"
            };
            s.shortcuts(
                &KeyDownEvent {
                    keystroke: Keystroke::parse(reload_key).unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                },
                w,
                cx,
            );
            {
                let p = reload_pane.read(cx);
                assert_eq!(p.connection, ConnectionState::Connecting);
                assert!(p.restoring);
                assert_eq!(p.status, "Connecting…");
                assert!(!p.sending);
                assert_eq!(p.waiting, 0);
                assert!(p.activity.is_empty());
                assert!(p.files.is_null());
            }
            reload_pane.update(cx, |p, _| {
                p.connection = ConnectionState::Connected;
                p.restoring = false;
                p.status.clear();
            });

            s.show(Page::Switch, w, cx);
            // Switch lists 2 open panes (most recently used first) + only the 1 non-open catalogue session (sess-other).
            let (p1, p2) = (s.remote[&1], s.remote[&2]);
            let switch_items = s.picker_items(cx);
            assert_eq!(switch_items.len(), 3);
            assert!(matches!(switch_items[0], picker::PickerItem::OpenPane(id) if id == p2));
            assert!(matches!(switch_items[1], picker::PickerItem::OpenPane(id) if id == p1));
            s.open_create_session(w, cx);
            assert!(s.page == Page::SessionForm);
            assert_eq!(s.form.origin, "https://outpost.example.net");
            s.show(Page::Terminal, w, cx);
        });
        // Verify iTerm2-style overlay scrollbar: hover reveal, track jump, off-lane thumb drag,
        // Alt+click page scroll, keyboard scrollback shortcuts, and auto-hide in alt-screen.
        let scroll_pane = ws.read(cx).active().unwrap();
        scroll_pane.update(cx, |p, cx| {
            p.reset(60, 12);
            for i in 0..200 {
                p.feed(format!("scrollback line {i}\r\n").as_bytes(), cx);
            }
            p.grid_visible = true;
        });
        w.draw(cx).clear(cx);
        let hist = scroll_pane.read(cx).history_size_for_test();
        assert!(hist >= 180);
        assert_eq!(scroll_pane.read(cx).display_offset_for_test(), 0);
        let pb = scroll_pane.read(cx).bounds_for_test();
        let bar_x = pb.right() - px(4.);
        let mid_y = pb.top() + pb.size.height * 0.5;
        let top_y = pb.top() + px(8.);
        let bot_y = pb.bottom() - px(8.);

        // Hovering the right-edge lane expands the scrollbar; moving into text collapses it.
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(bar_x, mid_y),
                pressed_button: None,
                modifiers: Default::default(),
            }),
            cx,
        );
        assert!(scroll_pane.read(cx).scrollbar_hovered_for_test());
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(pb.left() + px(20.), mid_y),
                pressed_button: None,
                modifiers: Default::default(),
            }),
            cx,
        );
        assert!(!scroll_pane.read(cx).scrollbar_hovered_for_test());

        // Clicking top of track jumps straight to top of scrollback, then dragging horizontally
        // off-lane down to middle and bottom scrubs continuously without selecting terminal text.
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: point(bar_x, top_y),
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        assert_eq!(scroll_pane.read(cx).display_offset_for_test(), hist);
        assert!(!scroll_pane.read(cx).has_selection());
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(pb.left() + px(10.), mid_y),
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
            cx,
        );
        let mid_offset = scroll_pane.read(cx).display_offset_for_test();
        assert!(
            mid_offset > hist / 4 && mid_offset < hist * 3 / 4,
            "dragging thumb to middle must scrub mid-scrollback, got {mid_offset}/{hist}"
        );
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(pb.left() + px(10.), bot_y),
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
            cx,
        );
        assert_eq!(scroll_pane.read(cx).display_offset_for_test(), 0);
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: point(pb.left() + px(10.), bot_y),
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        assert!(!scroll_pane.read(cx).has_selection());

        // Alt+click above thumb pages up cleanly.
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: point(bar_x, top_y),
                button: MouseButton::Left,
                modifiers: Modifiers::alt(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        let paged = scroll_pane.read(cx).display_offset_for_test();
        assert!(paged > 0 && paged < hist);

        // Keyboard scrollback shortcuts: Shift+Home -> top, Shift+End -> bottom, Shift+PageUp -> page up.
        scroll_pane.update(cx, |p, cx| {
            p.key_for_test("shift-home", w, cx);
            assert_eq!(p.display_offset_for_test(), hist);
            p.key_for_test("shift-end", w, cx);
            assert_eq!(p.display_offset_for_test(), 0);
            p.key_for_test("shift-pageup", w, cx);
            assert!(p.display_offset_for_test() > 0);
            p.key_for_test("shift-pagedown", w, cx);
            assert_eq!(p.display_offset_for_test(), 0);
            // Entering alt-screen hides the scrollbar cleanly.
            p.feed(b"\x1b[?1049h", cx);
        });
        w.draw(cx).clear(cx);
        assert!(!scroll_pane.read(cx).scrollbar_hovered_for_test());
        scroll_pane.update(cx, |p, cx| p.feed(b"\x1b[?1049l", cx));
    })?;
    draw_remote(&mut test);
    let mut saw_reconnect = false;
    while let Ok(cmd) = commands.try_recv() {
        if cmd["op"] == "reconnect" {
            saw_reconnect = true;
        }
    }
    assert!(
        saw_reconnect,
        "reload shortcut must send reconnect for remote pane"
    );

    test.update_window(window.into(), |_, w, _| w.activate_window())?;
    test.run_until_parked();
    assert_eq!(focused(), vec![(2, false)]);
    test.update_window(remote_window.into(), |_, w, _| w.activate_window())?;
    test.run_until_parked();
    assert_eq!(focused(), vec![(2, true)], "a hidden tab must stay unread");
    test.update_window(remote_window.into(), |_, w, _| w.remove_window())?;
    test.run_until_parked();

    // Verify startup cloak prevents Page::Home from flashing while waiting for the service's
    // prefs, and lifts cleanly on either "prefs" or a service startup "error".
    {
        let saved_prefs = test.update(|cx| cx.global::<crate::hub::Hub>().prefs.clone());
        let (cloak_bridge, _) = Bridge::recording();
        test.update(|cx| {
            let hub = cx.global_mut::<crate::hub::Hub>();
            hub.bridge = Some(cloak_bridge);
            hub.prefs = None;
        });
        let cloak_win = test.open_window(size(px(700.), px(500.)), |w, cx| {
            cx.new(|cx| Workspace::new(true, w, cx))
        })?;
        test.update_window(cloak_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            assert!(ws.read(cx).startup_cloak);
            assert!(ws.read(cx).startup_local);
            assert!(ws.read(cx).tabs.is_empty());
            w.draw(cx).clear(cx);
            let prefs_event = saved_prefs.as_ref().unwrap().to_event();
            ws.update(cx, |s, cx| s.event(prefs_event, w, cx));
            assert!(!ws.read(cx).startup_cloak);
            assert!(!ws.read(cx).startup_local);
            assert!(ws.read(cx).page == Page::Terminal);
            assert_eq!(ws.read(cx).tabs.len(), 1);
            // Overflow the 700px (compact) title bar with 7 tabs and verify:
            // - compact bar keeps >= 56px window-drag area and generous scrollable tab strip
            // - opening tab 7 auto-scrolls the strip right on frame 0
            // - selecting tab 0 auto-scrolls the strip back to the start
            // - the overflow menu renders cleanly and tooltips stay neutral monochrome.
            let first_pane = ws.read(cx).tabs[0].active;
            ws.update(cx, |s, cx| {
                for _ in 0..6 {
                    s.local(None, w, cx);
                }
            });
            w.draw(cx).clear(cx);
            let drag_bar = ws
                .read(cx)
                .drag
                .empty_bar
                .bounds()
                .expect("window drag area laid out");
            assert!(
                drag_bar.size.width >= px(55.5),
                "compact window-drag-area must keep >= 56px even with overflowing tabs, got {:?}",
                drag_bar.size.width
            );
            let strip_bounds = ws.read(cx).drag.strip.bounds();
            assert!(
                strip_bounds.size.width >= px(240.),
                "compact bar should preserve roomy tab strip, got {:?}",
                strip_bounds.size.width
            );
            assert!(
                ws.read(cx).drag.strip.max_offset().x > px(0.),
                "7 tabs on 700px window should overflow horizontally"
            );
            assert!(
                ws.read(cx).drag.strip.offset().x < px(0.),
                "active last tab should auto-scroll into view on frame 0, got {:?}",
                ws.read(cx).drag.strip.offset().x
            );
            // Let the edge fades reflect the scroll offset measured on the first frame.
            w.draw(cx).clear(cx);
            check_tab_drag(&ws, w, cx).unwrap();
            ws.update(cx, |s, cx| s.select(first_pane, w, cx));
            w.draw(cx).clear(cx);
            assert_eq!(
                ws.read(cx).drag.strip.offset().x,
                px(0.),
                "selecting first tab must scroll strip back to 0"
            );
            ws.update(cx, |s, cx| s.set_bar_menu(true, cx));
            w.draw(cx).clear(cx);
            assert_eq!(ws.read(cx).overlay, Some(OverlayMenu::BarOverflow));
            ws.update(cx, |s, cx| s.set_bar_menu(false, cx));
            let theme = cx.theme();
            assert!(
                theme.tooltip_bg.s < 0.01 && theme.tooltip_border.s < 0.01,
                "tooltip colors must stay neutral monochrome, got bg={:?} border={:?}",
                theme.tooltip_bg,
                theme.tooltip_border
            );
        })?;
        test.update_window(cloak_win.into(), |_, w, _| w.remove_window())?;
        test.run_until_parked();

        // Overflowing tab strip at fractional DPI (1.25x) must clip strictly to its snapped
        // device-pixel bounds without leaking 1px of un-faded tab glyphs past the right fade
        // edge when `bounds.right() * 1.25` overshoots an integer due to f32 round-trip error.
        {
            struct BrightBackdrop {
                ws: Entity<Workspace>,
            }
            impl Render for BrightBackdrop {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    div().size_full().bg(rgb(0xfcfcfc)).child(self.ws.clone())
                }
            }
            let (b, _) = Bridge::recording();
            let mut ws_holder: Option<Entity<Workspace>> = None;
            let glass_win = test.open_window(size(px(861.), px(160.)), |w, cx| {
                let ws = cx.new(|cx| {
                    let mut ws = Workspace::new(false, w, cx);
                    ws.bridge = Some(b);
                    ws.traffic_lights = false;
                    ws
                });
                ws_holder = Some(ws.clone());
                cx.new(|_| BrightBackdrop { ws })
            })?;
            let glass_ws = ws_holder.unwrap();
            let scale = 1.25_f32;
            test.simulate_window_scale_factor_change(glass_win.into(), scale);
            let (strip_left_px, strip_right_px) =
                test.update_window(glass_win.into(), |_, w, cx| {
                    w.activate_window();
                    glass_ws.update(cx, |s, cx| {
                        s.show(Page::Terminal, w, cx);
                        for (pane_id, title) in [
                            (101, "outpost"),
                            (102, "bluesky"),
                            (103, "terminal"),
                            (104, "toolshub"),
                            (105, "gpui-fork"),
                            (106, "gateway"),
                            (107, "docs-site"),
                            (108, "infra-ops"),
                            (109, "mobile-app"),
                        ] {
                            s.event(
                                json!({
                                    "event": "opened",
                                    "pane": pane_id,
                                    "title": title,
                                    "server": "https://outpost.example.com",
                                    "tool": "claude",
                                    "sessionKey": format!("glass-{pane_id}")
                                }),
                                w,
                                cx,
                            );
                        }
                        let first_id = s.tabs[0].active;
                        s.select(first_id, w, cx);
                    });
                    w.draw(cx).clear(cx);
                    glass_ws
                        .read(cx)
                        .drag
                        .strip
                        .set_offset(point(px(-86.), px(0.)));
                    w.draw(cx).clear(cx);
                    w.draw(cx).clear(cx);
                    let sb = glass_ws.read(cx).drag.strip.bounds();
                    (
                        (f32::from(sb.left()) * scale).round() as u32,
                        (f32::from(sb.right()) * scale).round() as u32,
                    )
                })?;
            let shot = test.capture_screenshot(glass_win.into())?;
            let ref_px = shot.get_pixel(strip_right_px + 2, 4).0;
            // Right edge fade is active immediately inside `strip_right_px`.
            let faded_px = shot.get_pixel(strip_right_px - 1, 4).0;
            assert!(
                faded_px[0] + 20 < ref_px[0],
                "expected right fade overlay at x={}, got {faded_px:?} vs bar {ref_px:?}",
                strip_right_px - 1
            );
            // The physical column immediately past the snapped right edge (`strip_right_px`) must
            // contain zero leaked un-faded glyph pixels across the full titlebar above the hairline.
            for y in 0..48 {
                let p = shot.get_pixel(strip_right_px, y).0;
                assert_eq!(
                    p, ref_px,
                    "clipped tab pixel leaked past right fade edge at x={strip_right_px}, y={y}: got {p:?}, expected bar {ref_px:?} (strip_left_px={strip_left_px})"
                );
            }
            test.update_window(glass_win.into(), |_, w, _| w.remove_window())?;
            test.run_until_parked();
        }

        // If the session service errors before sending prefs, the cloak lifts, the fallback shell opens,
        // and the error banner stays visible.
        let err_win = test.open_window(size(px(700.), px(500.)), |w, cx| {
            cx.new(|cx| Workspace::new(true, w, cx))
        })?;
        test.update_window(err_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            assert!(ws.read(cx).startup_cloak);
            ws.update(cx, |s, cx| {
                s.event(
                    json!({"event":"error","message":"Could not read settings"}),
                    w,
                    cx,
                )
            });
            assert!(!ws.read(cx).startup_cloak);
            assert!(ws.read(cx).page == Page::Terminal);
            assert_eq!(ws.read(cx).tabs.len(), 1);
            assert_eq!(ws.read(cx).message, "Could not read settings");
        })?;
        test.update_window(err_win.into(), |_, w, _| w.remove_window())?;
        test.update(|cx| {
            let hub = cx.global_mut::<crate::hub::Hub>();
            hub.bridge = None;
            hub.prefs = saved_prefs;
        });
        test.run_until_parked();
    }
    // Verify keyboard shortcuts work reliably across focus loss, Windows shifted keys,
    // tab/pane navigation, font sizing, and close requests.
    {
        let sc_win = test.open_window(size(px(900.), px(600.)), |w, cx| {
            cx.new(|cx| Workspace::new(false, w, cx))
        })?;
        let dispatch_key = |w: &mut Window, cx: &mut App, keystroke: Keystroke, is_held: bool| {
            w.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke,
                    is_held,
                    prefer_character_input: false,
                }),
                cx,
            );
        };
        let mac = cfg!(target_os = "macos");
        let new_tab = Keystroke::parse(if mac { "cmd-t" } else { "ctrl-shift-t" }).unwrap();
        let split_col = Keystroke::parse(if mac { "cmd-d" } else { "ctrl-shift-d" }).unwrap();
        let split_row = Keystroke::parse(if mac { "cmd-shift-d" } else { "ctrl-alt-d" }).unwrap();
        let zoom_key =
            Keystroke::parse(if mac { "cmd-shift-enter" } else { "ctrl-alt-enter" }).unwrap();
        let pane_next =
            Keystroke::parse(if mac { "cmd-alt-right" } else { "ctrl-alt-right" }).unwrap();
        let pane_prev =
            Keystroke::parse(if mac { "cmd-alt-left" } else { "ctrl-alt-left" }).unwrap();
        let settings_key = Keystroke::parse(if mac { "cmd-," } else { "ctrl-," }).unwrap();
        let tab_1 = Keystroke::parse(if mac { "cmd-1" } else { "alt-1" }).unwrap();
        let tab_last = Keystroke::parse(if mac { "cmd-9" } else { "alt-9" }).unwrap();
        let font_up = Keystroke::parse(if mac { "cmd-=" } else { "ctrl-=" }).unwrap();
        let font_down = Keystroke::parse(if mac { "cmd--" } else { "ctrl--" }).unwrap();
        let font_reset = Keystroke::parse(if mac { "cmd-0" } else { "ctrl-0" }).unwrap();
        let close_pane = Keystroke::parse(if mac { "cmd-w" } else { "ctrl-shift-w" }).unwrap();
        let close_tab = Keystroke::parse(if mac { "cmd-alt-w" } else { "ctrl-alt-w" }).unwrap();

        test.update_window(sc_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            w.draw(cx).clear(cx);
            assert!(ws.read(cx).page == Page::Home);
            // Shortcuts must work immediately on Page::Home without clicking first.
            dispatch_key(w, cx, new_tab.clone(), false);
            assert_eq!(ws.read(cx).tabs.len(), 1);
            assert!(ws.read(cx).page == Page::Terminal);
            // Auto-repeat must not spawn extra tabs.
            dispatch_key(w, cx, new_tab.clone(), true);
            assert_eq!(ws.read(cx).tabs.len(), 1);

            // Simulate clicking a non-focusable area (blur) and verify shortcuts still work.
            w.draw(cx).clear(cx);
            w.blur(cx);
            dispatch_key(w, cx, new_tab.clone(), false);
            assert_eq!(ws.read(cx).tabs.len(), 2);
            dispatch_key(w, cx, new_tab.clone(), false);
            assert_eq!(ws.read(cx).tabs.len(), 3);
            let tab_ids: Vec<Id> = ws.read(cx).tabs.iter().map(|t| t.id).collect();

            // Tab switching: Alt+1 / Cmd+1 -> first, Alt+9 / Cmd+9 -> last, Ctrl+Tab, Ctrl+PageUp/Down.
            dispatch_key(w, cx, tab_1.clone(), false);
            assert_eq!(ws.read(cx).current, 0);
            dispatch_key(w, cx, tab_last.clone(), false);
            assert_eq!(ws.read(cx).current, 2);
            if !mac {
                // As in browsers, Ctrl+1–8 picks a tab and Ctrl+9 the last; Alt still works.
                dispatch_key(w, cx, Keystroke::parse("ctrl-2").unwrap(), false);
                assert_eq!(ws.read(cx).current, 1);
                dispatch_key(w, cx, Keystroke::parse("ctrl-1").unwrap(), false);
                assert_eq!(ws.read(cx).current, 0);
                dispatch_key(w, cx, Keystroke::parse("ctrl-9").unwrap(), false);
                assert_eq!(ws.read(cx).current, 2);
                dispatch_key(w, cx, Keystroke::parse("ctrl-8").unwrap(), false);
                assert_eq!(ws.read(cx).current, 2, "a tab number past the last does nothing");
            }
            dispatch_key(w, cx, Keystroke::parse("ctrl-tab").unwrap(), false);
            assert_eq!(ws.read(cx).current, 0);
            dispatch_key(w, cx, Keystroke::parse("ctrl-shift-tab").unwrap(), false);
            assert_eq!(ws.read(cx).current, 2);
            dispatch_key(w, cx, Keystroke::parse("ctrl-pageup").unwrap(), false);
            assert_eq!(ws.read(cx).current, 1);
            dispatch_key(w, cx, Keystroke::parse("ctrl-pagedown").unwrap(), false);
            assert_eq!(ws.read(cx).current, 2);

            // Reorder active tab left and back right via Ctrl+Shift+PageUp / PageDown.
            dispatch_key(w, cx, Keystroke::parse("ctrl-shift-pageup").unwrap(), false);
            assert_eq!(ws.read(cx).current, 1);
            assert_eq!(ws.read(cx).tabs[1].id, tab_ids[2]);
            dispatch_key(
                w,
                cx,
                Keystroke::parse("ctrl-shift-pagedown").unwrap(),
                false,
            );
            assert_eq!(ws.read(cx).current, 2);
            assert_eq!(ws.read(cx).tabs[2].id, tab_ids[2]);

            // Split shortcuts open the split chooser menu centered inside the active pane
            // instead of spawning immediately.
            let initial_pane = ws.read(cx).tabs[2].active;
            dispatch_key(w, cx, split_col.clone(), false);
            assert!(
                matches!(
                    ws.read(cx).overlay,
                    Some(OverlayMenu::Split(id, Axis::Across, _, true)) if id == initial_pane
                ),
                "split right shortcut must open centered split chooser menu for the active pane"
            );
            assert_eq!(ws.read(cx).tabs[2].active, initial_pane);
            // Escape cancels the split chooser without splitting.
            dispatch_key(w, cx, Keystroke::parse("escape").unwrap(), false);
            assert!(ws.read(cx).overlay.is_none());
            assert!(matches!(ws.read(cx).tabs[2].layout, Layout::Pane(id) if id == initial_pane));

            // Re-open split right menu; the first entry ("Local terminal") is pre-focused so
            // immediate Enter activates it without an extra Down press.
            dispatch_key(w, cx, split_col.clone(), false);
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        test.update_window(sc_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            let initial_pane = ws.read(cx).tabs[2].active;
            w.draw(cx).clear(cx);
            let enter = Keystroke::parse("enter").unwrap();
            w.dispatch_keystroke(enter.clone(), cx);
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
            let second_pane = ws.read(cx).tabs[2].active;
            assert_ne!(second_pane, initial_pane);
            assert!(ws.read(cx).overlay.is_none());
            assert!(matches!(
                ws.read(cx).tabs[2].layout,
                Layout::Split {
                    axis: Axis::Across,
                    ..
                }
            ));

            // Split down shortcut opens the centered split chooser for Axis::Down.
            dispatch_key(w, cx, split_row.clone(), false);
            let expected_center_x = ws
                .read(cx)
                .watches
                .get(&second_pane)
                .and_then(|(_, snap)| snap.bounds())
                .filter(|b| b.size.width > px(1.))
                .map(|b| b.left() + b.size.width * 0.5);
            let overlay_now = ws.read(cx).overlay;
            assert!(
                matches!(
                    overlay_now,
                    Some(OverlayMenu::Split(id, Axis::Down, pos, true))
                        if id == second_pane
                            && expected_center_x
                                .is_some_and(|cx_pos| (pos.x - cx_pos).abs() < px(1.))
                ),
                "unexpected overlay={overlay_now:?} second_pane={second_pane:?} expected_center_x={expected_center_x:?}"
            );
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        test.update_window(sc_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            let second_pane = ws.read(cx).tabs[2].active;
            w.draw(cx).clear(cx);
            // Arrow-key rollover (Down -> Up -> Enter before arrow KeyUp) still commits cleanly.
            let down = Keystroke::parse("down").unwrap();
            let up = Keystroke::parse("up").unwrap();
            let enter = Keystroke::parse("enter").unwrap();
            w.dispatch_keystroke(down.clone(), cx);
            w.dispatch_keystroke(up.clone(), cx);
            w.dispatch_keystroke(enter.clone(), cx);
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: up }), cx);
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: down }), cx);
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
            let third_pane = ws.read(cx).tabs[2].active;
            assert_ne!(third_pane, second_pane);
            assert!(ws.read(cx).overlay.is_none());

            // Selecting Outpost session… from a split menu enters Page::Choose with split_at set,
            // and pressing Escape clears split_at cleanly.
            ws.update(cx, |s, cx| {
                s.accounts = json!({"accounts":[{"origin":"https://example.com","account":{"id":"test"},"canCreate":true}]});
                s.open_split_menu(Some(third_pane), Axis::Down, None, w, cx);
            });
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        test.update_window(sc_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            let third_pane = ws.read(cx).tabs[2].active;
            w.draw(cx).clear(cx);
            // Up wraps to the last entry ("Outpost session…").
            w.dispatch_keystroke(Keystroke::parse("up").unwrap(), cx);
            let enter = Keystroke::parse("enter").unwrap();
            w.dispatch_keystroke(enter.clone(), cx);
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
            assert!(ws.read(cx).page == Page::Choose);
            assert_eq!(ws.read(cx).split_at, Some((third_pane, Axis::Down)));
            assert!(ws.read(cx).overlay.is_none());
            dispatch_key(w, cx, Keystroke::parse("escape").unwrap(), false);
            assert!(ws.read(cx).page == Page::Terminal);
            assert_eq!(ws.read(cx).split_at, None);

            // Context menu -> split transitions cleanly to OverlayMenu::Split at the same anchor.
            let ctx_pos = point(px(320.), px(220.));
            ws.update(cx, |s, cx| {
                s.open_context_menu(third_pane, ctx_pos, cx);
                s.open_split_menu(Some(third_pane), Axis::Across, Some(ctx_pos), w, cx);
            });
            assert_eq!(
                ws.read(cx).overlay,
                Some(OverlayMenu::Split(third_pane, Axis::Across, ctx_pos, false))
            );
            ws.update(cx, |s, cx| s.close_split_menu(w, cx));
            assert!(ws.read(cx).overlay.is_none());

            // Top-bar split button toggles Axis::Across on left-click, switches to Axis::Down on
            // right-click without getting clobbered by outside-click dismissal, and closes on repeat.
            w.draw(cx).clear(cx);
            let split_btn_x = if cfg!(windows) { 693. } else { 843. };
            let split_btn_pos = point(px(split_btn_x), px(20.));
            let press_split = |w: &mut Window, cx: &mut App, button: MouseButton| {
                w.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position: split_btn_pos,
                        button,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                w.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: split_btn_pos,
                        button,
                        modifiers: Default::default(),
                        click_count: 1,
                    }),
                    cx,
                );
                w.draw(cx).clear(cx);
            };
            press_split(w, cx, MouseButton::Left);
            assert!(
                matches!(
                    ws.read(cx).overlay,
                    Some(OverlayMenu::Split(id, Axis::Across, _, false)) if id == third_pane
                ),
                "left-clicking toolbar split button must open Axis::Across split menu"
            );
            press_split(w, cx, MouseButton::Right);
            assert!(
                matches!(
                    ws.read(cx).overlay,
                    Some(OverlayMenu::Split(id, Axis::Down, _, false)) if id == third_pane
                ),
                "right-clicking toolbar split button while open must switch to Axis::Down"
            );
            press_split(w, cx, MouseButton::Right);
            assert!(
                ws.read(cx).overlay.is_none(),
                "repeat right-click on toolbar split button must close the split menu"
            );

            // Multi-profile split chooser lists all local profiles and opens the selected one.
            let alt_exe = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
            ws.update(cx, |s, _| {
                s.prefs.profiles = vec![
                    crate::prefs::ShellProfile {
                        id: "primary".into(),
                        name: "Primary Shell".into(),
                        executable: alt_exe.into(),
                        args: vec![],
                    },
                    crate::prefs::ShellProfile {
                        id: "secondary".into(),
                        name: "Secondary Shell".into(),
                        executable: alt_exe.into(),
                        args: vec![],
                    },
                ];
            });
            dispatch_key(w, cx, split_col.clone(), false);
            w.draw(cx).clear(cx);
        })?;
        test.run_until_parked();
        if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
            test.advance_clock(gpui::components::ANIM_FAST);
            test.update_window(sc_win.into(), |_, w, cx| w.draw(cx).clear(cx))?;
            test.capture_screenshot(sc_win.into())?
                .save(PathBuf::from(dir).join("split-menu.png"))?;
        }
        test.update_window(sc_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            let third_pane = ws.read(cx).tabs[2].active;
            let alt_title = if cfg!(windows) { "cmd" } else { "sh" };
            w.draw(cx).clear(cx);
            // Primary Shell is pre-focused, so one Down picks the second profile ("Secondary Shell").
            w.dispatch_keystroke(Keystroke::parse("down").unwrap(), cx);
            let enter = Keystroke::parse("enter").unwrap();
            w.dispatch_keystroke(enter.clone(), cx);
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
            let fourth_pane = ws.read(cx).tabs[2].active;
            assert_ne!(fourth_pane, third_pane);
            assert_eq!(ws.read(cx).panes[&fourth_pane].read(cx).title, alt_title);
            assert!(ws.read(cx).overlay.is_none());

            // Pane cycling forward & backward, and zoom toggle.
            dispatch_key(w, cx, pane_prev, false);
            let prev_pane = ws.read(cx).tabs[2].active;
            assert_ne!(prev_pane, fourth_pane);
            dispatch_key(w, cx, pane_next, false);
            assert_eq!(ws.read(cx).tabs[2].active, fourth_pane);
            dispatch_key(w, cx, zoom_key.clone(), false);
            assert!(ws.read(cx).tabs[2].zoom);
            dispatch_key(w, cx, zoom_key, false);
            assert!(!ws.read(cx).tabs[2].zoom);

            // Settings shortcut (Ctrl+, on Win/Linux, Cmd+, on macOS) + Windows shifted Ctrl+<.
            dispatch_key(w, cx, settings_key, false);
            assert!(ws.read(cx).page == Page::Settings);
            dispatch_key(w, cx, Keystroke::parse("escape").unwrap(), false);
            assert!(ws.read(cx).page == Page::Terminal);
            if !mac {
                dispatch_key(
                    w,
                    cx,
                    Keystroke {
                        modifiers: Modifiers::control(),
                        key: "<".into(),
                        key_char: None,
                    },
                    false,
                );
                assert!(ws.read(cx).page == Page::Settings);
                dispatch_key(w, cx, Keystroke::parse("escape").unwrap(), false);
            }

            // Font size shortcuts (+1, shifted +, -1, reset 0) and ensure Ctrl+_ is untouched.
            assert!((ws.read(cx).prefs.font_size - DEFAULT_FONT_SIZE).abs() < 0.01);
            dispatch_key(w, cx, font_up, false);
            assert!((ws.read(cx).prefs.font_size - (DEFAULT_FONT_SIZE + 1.0)).abs() < 0.01);
            dispatch_key(
                w,
                cx,
                Keystroke {
                    modifiers: if mac {
                        Modifiers::command()
                    } else {
                        Modifiers::control()
                    },
                    key: "+".into(),
                    key_char: None,
                },
                false,
            );
            assert!((ws.read(cx).prefs.font_size - (DEFAULT_FONT_SIZE + 2.0)).abs() < 0.01);
            dispatch_key(w, cx, font_down, false);
            assert!((ws.read(cx).prefs.font_size - (DEFAULT_FONT_SIZE + 1.0)).abs() < 0.01);
            if !mac {
                // Ctrl+_ (readline undo) must not be hijacked as font zoom out.
                dispatch_key(
                    w,
                    cx,
                    Keystroke {
                        modifiers: Modifiers::control(),
                        key: "_".into(),
                        key_char: None,
                    },
                    false,
                );
                assert!(
                    (ws.read(cx).prefs.font_size - (DEFAULT_FONT_SIZE + 1.0)).abs() < 0.01
                );
            }
            dispatch_key(w, cx, font_reset, false);
            assert!((ws.read(cx).prefs.font_size - DEFAULT_FONT_SIZE).abs() < 0.01);

            // Close focused pane & close current tab shortcuts open close confirmation.
            assert!(!ws.read(cx).close_pending);
            dispatch_key(w, cx, close_pane, false);
            assert!(ws.read(cx).close_pending);
            ws.update(cx, |s, _| s.close_pending = false);
            dispatch_key(w, cx, close_tab, false);
            assert!(ws.read(cx).close_pending);
            ws.update(cx, |s, _| s.close_pending = false);

            // Tab right-click context menu must NEVER change the active tab or replace the pane's content.
            w.draw(cx).clear(cx);
            assert_eq!(ws.read(cx).current, 2);
            assert!(ws.read(cx).page == Page::Terminal);
            let first_tab_id = ws.read(cx).tabs[0].id;
            let active_tab_id = ws.read(cx).tabs[2].id;
            let first_tab_x = if mac { 160. } else { 90. };
            // Hovering an inactive tab tracks hovered_tab so dividers hide on both sides.
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(first_tab_x), px(20.)),
                    pressed_button: None,
                    modifiers: Default::default(),
                }),
                cx,
            );
            w.draw(cx).clear(cx);
            assert_eq!(ws.read(cx).hovered_tab, Some(first_tab_id));
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(first_tab_x), px(200.)),
                    pressed_button: None,
                    modifiers: Default::default(),
                }),
                cx,
            );
            w.draw(cx).clear(cx);
            assert_eq!(ws.read(cx).hovered_tab, None);
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: point(px(first_tab_x), px(20.)),
                    button: MouseButton::Right,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.draw(cx).clear(cx);
            assert!(
                matches!(ws.read(cx).overlay, Some(OverlayMenu::Tab(id, _)) if id == first_tab_id),
                "right-clicking inactive tab must open context menu for that tab"
            );
            assert_eq!(
                ws.read(cx).current,
                2,
                "right-clicking an inactive tab must not switch the active tab"
            );
            assert!(
                ws.read(cx).page == Page::Terminal,
                "right-clicking a tab must never replace the terminal view"
            );
            // Escape closes the tab context menu and leaves the terminal active.
            dispatch_key(w, cx, Keystroke::parse("escape").unwrap(), false);
            w.draw(cx).clear(cx);
            assert!(ws.read(cx).overlay.is_none());
            assert!(ws.read(cx).page == Page::Terminal);

            // Moving an inactive tab via tab menu keeps the current active tab selected.
            ws.update(cx, |s, cx| s.move_tab_by_id(first_tab_id, 1, cx));
            assert_eq!(ws.read(cx).tabs[1].id, first_tab_id);
            assert_eq!(ws.read(cx).tabs[ws.read(cx).current].id, active_tab_id);

            // Lightweight tab rename overlay keeps Page::Terminal intact and commits on Enter.
            ws.update(cx, |s, cx| s.open_tab_rename(first_tab_id, w, cx));
            w.draw(cx).clear(cx);
            assert_eq!(
                ws.read(cx).overlay,
                Some(OverlayMenu::TabRename(first_tab_id))
            );
            assert!(ws.read(cx).page == Page::Terminal);
            ws.update(cx, |s, cx| {
                s.tab_rename_input
                    .update(cx, |input, cx| input.set_value_silent("Build shell", cx));
            });
            dispatch_key(w, cx, Keystroke::parse("enter").unwrap(), false);
        })?;
        test.run_until_parked();
        test.update_window(sc_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            let active_tab_id = ws.read(cx).tabs[ws.read(cx).current].id;
            assert!(ws.read(cx).overlay.is_none());
            assert_eq!(ws.read(cx).tabs[1].name, "Build shell");
            assert!(ws.read(cx).page == Page::Terminal);

            // Close other tabs requests confirmation for all tabs except the chosen one.
            ws.update(cx, |s, cx| s.close_other_tabs(active_tab_id, w, cx));
            assert!(ws.read(cx).close_pending);
            ws.update(cx, |s, _| s.close_pending = false);
        })?;
        // Verify Escape also closes an open tab context menu after PopupMenu deferred focus settles.
        let first_tab_x = if mac { 160. } else { 90. };
        test.update_window(sc_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            let first_tab_id = ws.read(cx).tabs[0].id;
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: point(px(first_tab_x), px(20.)),
                    button: MouseButton::Right,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.draw(cx).clear(cx);
            assert!(
                matches!(ws.read(cx).overlay, Some(OverlayMenu::Tab(id, _)) if id == first_tab_id)
            );
        })?;
        test.run_until_parked();
        test.update_window(sc_win.into(), |root, w, cx| {
            let ws = root.downcast::<Workspace>().unwrap();
            w.draw(cx).clear(cx);
            dispatch_key(w, cx, Keystroke::parse("escape").unwrap(), false);
            w.draw(cx).clear(cx);
            assert!(ws.read(cx).overlay.is_none());
            assert!(ws.read(cx).page == Page::Terminal);
        })?;
        test.update_window(sc_win.into(), |_, w, _| w.remove_window())?;
        test.run_until_parked();
    }
    // Open the menu from the real + target. Dismissing it must leave the workspace alone.
    let x = if cfg!(target_os = "macos") { 132. } else { 62. };
    let menu_open = |test: &mut HeadlessAppContext| {
        test.update_window(window.into(), |root, _, cx| {
            let s = root.downcast::<Workspace>().unwrap();
            assert!(s.read(cx).tabs.is_empty());
            s.read(cx).overlay == Some(OverlayMenu::NewTab)
        })
        .unwrap()
    };
    click(&mut test, x, 20.)?;
    draw(&mut test);
    assert!(menu_open(&mut test));
    click(&mut test, x, 20.)?;
    draw(&mut test);
    assert!(!menu_open(&mut test));
    click(&mut test, x, 20.)?;
    draw(&mut test);
    click(&mut test, 950., 300.)?;
    draw(&mut test);
    assert!(!menu_open(&mut test));
    click(&mut test, x, 20.)?;
    draw(&mut test);
    test.update_window(window.into(), |_, w, cx| {
        w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx)
    })?;
    draw(&mut test);
    assert!(!menu_open(&mut test));
    click(&mut test, x, 20.)?;
    draw(&mut test);
    click(&mut test, x + 45., 99.)?;
    draw(&mut test);
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            assert!(s.page == Page::Home && s.overlay.is_none() && s.tabs.is_empty());
            assert!(s.address.read(cx).focus_handle(cx).is_focused(w));
            s.accounts = json!({"accounts":[{"origin":"https://example.com","account":{"id":"test"},"canCreate":true}]});
            cx.notify();
        })
    })?;
    click(&mut test, x, 20.)?;
    draw(&mut test);
    if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
        test.advance_clock(gpui::components::ANIM_FAST);
        draw(&mut test);
        test.capture_screenshot(window.into())?
            .save(PathBuf::from(dir).join("new-tab-menu.png"))?;
    }
    click(&mut test, x + 45., 99.)?;
    draw(&mut test);
    test.update_window(window.into(), |root, _, cx| {
        let s = root.downcast::<Workspace>().unwrap();
        assert!(
            s.read(cx).page == Page::Choose
                && s.read(cx).overlay.is_none()
                && s.read(cx).tabs.is_empty()
        );
    })?;
    click(&mut test, x, 20.)?;
    draw(&mut test);
    test.update_window(window.into(), |_, w, cx| {
        w.dispatch_keystroke(Keystroke::parse("down").unwrap(), cx);
        let enter = Keystroke::parse("enter").unwrap();
        w.dispatch_keystroke(enter.clone(), cx);
        w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: enter }), cx);
    })?;
    draw(&mut test);
    let p = test
        .update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().read(cx).active()
        })?
        .expect("New terminal button");
    test.update_window(window.into(), |_, w, cx| {
        let cmd = if cfg!(windows) {
            "echo NATIVE-PTY-42"
        } else {
            "printf 'NATIVE-PTY-%d\\n' $((6*7))"
        };
        p.update(cx, |pane, cx| {
            pane.replace_text_in_range(None, cmd, w, cx);
            pane.key_for_test("enter", w, cx);
        });
    })?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        draw(&mut test);
        if test.update(|cx| p.read(cx).screen_text().contains("NATIVE-PTY-42")) {
            break;
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "Shell output did not reach the Alacritty grid"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    #[cfg(unix)]
    let check_startup_size =
        |test: &mut HeadlessAppContext, pane: &Entity<Pane>| -> anyhow::Result<()> {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                draw(test);
                if test.update(|cx| {
                    let pane = pane.read(cx);
                    pane.measured_size().is_some_and(|(cols, rows)| {
                        (cols, rows) != (80, 24)
                            && pane
                                .screen_text()
                                .contains(&format!("INITIAL-SIZE={rows} {cols}"))
                    })
                }) {
                    return Ok(());
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "The shell did not start at the measured pane size"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
    #[cfg(unix)]
    check_startup_size(&mut test, &p)?;
    #[cfg(target_os = "macos")]
    {
        // Use a real raw-mode reader. An image-only Command-V must leave its first
        // byte available for the foreground program's own Control-V binding.
        let wait_for_output = |test: &mut HeadlessAppContext, marker: &str| -> anyhow::Result<()> {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                draw(test);
                if test.update(|cx| p.read(cx).screen_text().contains(marker)) {
                    return Ok(());
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "Missing local PTY output: {marker}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        test.update_window(window.into(), |_, w, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(
                r#"stty raw -echo; printf 'READER-%s\r\n' READY; v=$(dd bs=1 count=1 2>/dev/null | od -An -tu1 | tr -d ' '); stty sane; printf 'LOCAL-PASTE=%s\n' "$v""#.to_string()
            ));
            p.update(cx, |pane, cx| {
                pane.key_for_test("ctrl-v", w, cx);
                pane.key_for_test("enter", w, cx);
            });
        })?;
        wait_for_output(&mut test, "READER-READY")?;
        test.update_window(window.into(), |_, w, cx| {
            let image = gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                include_bytes!("../../../public/outpost-256.png").to_vec(),
            );
            cx.write_to_clipboard(ClipboardItem::new_image(&image));
            p.update(cx, |pane, cx| {
                pane.key_for_test("cmd-v", w, cx);
                pane.key_for_test("ctrl-v", w, cx);
            });
        })?;
        wait_for_output(&mut test, "LOCAL-PASTE=22")?;

        // Exercise the focused pane and Readline with the characters GPUI
        // reports on a US Mac keyboard. The shell owns word boundaries.
        test.update_window(window.into(), |_, w, cx| {
            p.update(cx, |pane, cx| {
                let cmd = concat!(
                    "INPUTRC=/dev/null /bin/bash --norc -c 'set -o emacs; ",
                    r#"read -er -p "WORD-"READY line; printf "EDITED=<%s>\n" "$line"'"#,
                );
                pane.replace_text_in_range(None, cmd, w, cx);
                pane.key_for_test("enter", w, cx);
            });
        })?;
        wait_for_output(&mut test, "WORD-READY")?;
        test.update_window(window.into(), |_, w, cx| {
            let mut input = ElementInputHandler::new(p.read(cx).bounds_for_test(), p.clone());
            input.replace_text_in_range(None, "one two", w, cx);
            for (chord, text, insert) in [("alt-b", "∫", "x"), ("alt-f", "ƒ", "y")] {
                let mut key = Keystroke::parse(chord).unwrap();
                key.key_char = Some(text.into());
                w.dispatch_event(
                    PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                        modifiers: key.modifiers,
                        ..Default::default()
                    }),
                    cx,
                );
                assert!(!input.prefers_ime_for_printable_keys(w, cx));
                assert!(w.dispatch_keystroke(key, cx));
                w.dispatch_event(PlatformInput::ModifiersChanged(Default::default()), cx);
                assert!(input.prefers_ime_for_printable_keys(w, cx));
                assert!(w.dispatch_keystroke(Keystroke::parse(insert).unwrap(), cx));
            }
            w.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
        })?;
        wait_for_output(&mut test, "EDITED=<one xtwoy>")?;
    }
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            let active = s.tabs[s.current].active;
            s.open_local(OpenTarget::Split(active, Axis::Across), None, w, cx);
        })
    })?;
    draw(&mut test);
    assert!(test.update_window(window.into(), |root, _, cx| {
        root.downcast::<Workspace>().unwrap().read(cx).panes.len() == 2
    })?);
    #[cfg(unix)]
    {
        let split_pane = test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>()
                .unwrap()
                .read(cx)
                .active()
                .unwrap()
        })?;
        check_startup_size(&mut test, &split_pane)?;
    }
    if let Some(dir) = std::env::var_os("OUTPOST_TEST_SCREENSHOTS") {
        test.capture_screenshot(window.into())?
            .save(PathBuf::from(dir).join("split.png"))?;
    }
    // Dragging a split pane header must immediately show cursor-following drag feedback even while
    // still over the source pane, and keep showing it over split drop targets until released.
    test.update_window(window.into(), |root, w, cx| {
        let ws = root.downcast::<Workspace>().unwrap();
        w.draw(cx).clear(cx);
        let left_id = ws.read(cx).tabs[0].layout.first();
        let left_bounds = ws.read(cx).watches[&left_id].1.bounds().unwrap();
        let header_start = point(left_bounds.left() + px(40.), left_bounds.top() + px(14.));
        let over_self = point(left_bounds.left() + px(70.), left_bounds.top() + px(60.));
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: header_start,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: over_self,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
            cx,
        );
        assert_eq!(ws.read(cx).drag.dragged_pane(), Some(left_id));
        assert!(
            ws.read(cx).drag_overlay(w).is_some(),
            "pane drag must render cursor-following feedback even over the source pane"
        );
        w.draw(cx).clear(cx);
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: over_self,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        assert!(ws.read(cx).drag.dragged_pane().is_none());
        assert!(ws.read(cx).drag_overlay(w).is_none());
    })?;
    // Exercise the same capture, geometry and release handlers as a physical drag.
    let gesture = |test: &mut HeadlessAppContext,
                   handle: AnyWindowHandle,
                   start: Point<Pixels>,
                   end: Point<Pixels>,
                   cancel: bool|
     -> anyhow::Result<()> {
        test.update_window(handle, |_, w, cx| {
            w.draw(cx).clear(cx);
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: start,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: end,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }),
                cx,
            );
            // A hover normally lasts across frames; insertion may change tab
            // widths before the mouse-up reaches its original window.
            w.draw(cx).clear(cx);
            for other in cx.windows().into_iter().filter(|h| *h != handle) {
                let _ = cx.update_window(other, |_, w, cx| w.draw(cx).clear(cx));
            }
            if cancel {
                w.dispatch_event(
                    PlatformInput::KeyDown(KeyDownEvent {
                        keystroke: Keystroke::parse("escape").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                );
            }
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: end,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })?;
        Ok(())
    };
    let header = test.update_window(window.into(), |root, _, cx| {
        let s = root.downcast::<Workspace>().unwrap();
        let s = s.read(cx);
        let first = s.tabs[0].layout.first();
        s.watches[&first].1.bounds().unwrap().origin + point(px(40.), px(12.))
    })?;
    let outside = point(px(1160.), px(220.));
    gesture(&mut test, window.into(), header, outside, true)?;
    assert_eq!(
        test.update(|cx| cx.windows().len()),
        1,
        "Escape must cancel a tear-off"
    );
    gesture(&mut test, window.into(), header, outside, false)?;
    draw(&mut test);
    let detached = test
        .update(|cx| cx.windows().into_iter().find(|h| *h != window.into()))
        .expect("off-window release creates window");
    let target = test.update_window(window.into(), |_, w, cx| {
        drag::to_desktop(w, point(px(50.), px(360.)), cx)
    })?;
    let (handle, drop) = test.update_window(detached, |root, w, cx| {
        w.draw(cx).clear(cx);
        let entity = root.downcast::<Workspace>().unwrap();
        let s = entity.read(cx);
        assert!(s.panes.values().any(|v| v == &p), "the original PTY moved");
        (
            s.drag.strip.bounds_for_item(0).unwrap().center(),
            drag::from_desktop(w, target, cx),
        )
    })?;
    gesture(&mut test, detached, handle, drop, false)?;
    draw(&mut test);
    assert_eq!(
        test.update(|cx| cx.windows().len()),
        1,
        "docking consumes the empty source window"
    );
    assert!(test.update_window(window.into(), |root, _, cx| {
        let entity = root.downcast::<Workspace>().unwrap();
        let s = entity.read(cx);
        s.tabs.len() == 1 && s.panes.len() == 2 && s.active().as_ref() == Some(&p)
    })?);
    assert!(test.update(|cx| p.read(cx).screen_text().contains("NATIVE-PTY-42")));
    // Pull a pane out of a group onto its own tab, then reorder the tabs.
    let (pane_header, bar_end) = test.update_window(window.into(), |root, _, cx| {
        let entity = root.downcast::<Workspace>().unwrap();
        let s = entity.read(cx);
        (
            s.watches[&s.tabs[0].active].1.bounds().unwrap().origin + point(px(35.), px(11.)),
            s.drag.empty_bar.bounds().unwrap().center(),
        )
    })?;
    gesture(&mut test, window.into(), pane_header, bar_end, false)?;
    draw(&mut test);
    let (tab_start, before, stable_ids) = test.update_window(window.into(), |root, _, cx| {
        let entity = root.downcast::<Workspace>().unwrap();
        let s = entity.read(cx);
        assert_eq!(s.tabs.len(), 2, "the pane was promoted to a tab");
        (
            s.drag.strip.bounds_for_item(1).unwrap().center(),
            s.drag.strip.bounds_for_item(0).unwrap().origin + point(px(8.), px(10.)),
            [s.tabs[0].id, s.tabs[1].id],
        )
    })?;
    test.update_window(window.into(), |root, w, cx| {
        check_tab_drag(&root.downcast::<Workspace>().unwrap(), w, cx)
    })??;
    gesture(&mut test, window.into(), tab_start, before, false)?;
    draw(&mut test);
    test.update_window(window.into(), |root, _, cx| {
        let entity = root.downcast::<Workspace>().unwrap();
        let s = entity.read(cx);
        assert_eq!([s.tabs[0].id, s.tabs[1].id], [stable_ids[1], stable_ids[0]]);
        assert_eq!(s.active().as_ref(), Some(&p));
    })?;
    // Move a nested layout as one tab, hover another window, cancel, then dock.
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            let active = s.tabs[s.current].active;
            s.open_local(OpenTarget::Split(active, Axis::Down), None, w, cx);
        });
    })?;
    draw(&mut test);
    let start = test.update_window(window.into(), |root, _, cx| {
        root.downcast::<Workspace>()
            .unwrap()
            .read(cx)
            .drag
            .strip
            .bounds_for_item(0)
            .unwrap()
            .center()
    })?;
    gesture(&mut test, window.into(), start, outside, false)?;
    draw(&mut test);
    let detached = test
        .update(|cx| cx.windows().into_iter().find(|h| *h != window.into()))
        .expect("nested tab detached");
    let tab_bar = test.update_window(window.into(), |root, w, cx| {
        let local = root
            .downcast::<Workspace>()
            .unwrap()
            .read(cx)
            .drag
            .empty_bar
            .bounds()
            .unwrap()
            .center();
        drag::to_desktop(w, local, cx)
    })?;
    let (start, end) = test.update_window(detached, |root, w, cx| {
        w.draw(cx).clear(cx);
        let root = root.downcast::<Workspace>().unwrap();
        let s = root.read(cx);
        assert_eq!(s.panes.len(), 2);
        (
            s.drag.strip.bounds_for_item(0).unwrap().center(),
            drag::from_desktop(w, tab_bar, cx),
        )
    })?;
    gesture(&mut test, detached, start, end, true)?;
    assert_eq!(test.update(|cx| cx.windows().len()), 2);
    gesture(&mut test, detached, start, end, false)?;
    draw(&mut test);
    assert_eq!(test.update(|cx| cx.windows().len()), 1);
    test.update_window(window.into(), |root, _, cx| {
        let root = root.downcast::<Workspace>().unwrap();
        let s = root.read(cx);
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.panes.len(), 3);
        assert!(matches!(
            s.tabs[s.current].layout,
            Layout::Split {
                axis: Axis::Down,
                ..
            }
        ));
        assert!(s.panes.values().any(|v| v == &p));
        assert!(p.read(cx).screen_text().contains("NATIVE-PTY-42"));
    })?;
    let mut prompts = gpui::TestApp::with_text_system_and_assets(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui::icons::LucideAssetSource::new()),
    );
    prompts.update(init_test);
    // Creating a session in a directory the machine lacks asks first, then creates
    // the session again with the directory; Cancel leaves the form as it was.
    {
        let (bridge, commands) = Bridge::recording();
        let mut form = prompts.open_window(move |w, cx| {
            let mut s = Workspace::new(false, w, cx);
            s.bridge = Some(bridge);
            s
        });
        let origin = "https://example.com";
        form.update(|s, w, cx| {
            s.create_form(origin.into(), "first".into(), w, cx);
            s.event(
                json!({"event":"targets","origin":origin,"accountId":"first","targets":[{"id":"machine","name":"dev-box"}]}),
                w,
                cx,
            );
            s.event(
                json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":["claude"],"missing":[]}),
                w,
                cx,
            );
            s.form.name.update(cx, |name, cx| name.set_value_silent("New project", cx));
            s.form.set_directory_silent("~/dev/new-project", cx);
            s.form.cancel_directory_lookups(false, cx);
        });
        let created = |commands: &crate::bridge::RecordedCommands| {
            std::iter::from_fn(|| commands.try_recv().ok()).find(|c| c["op"] == "create")
        };
        let missing = json!({"event":"error","window":1,"code":"directory-missing","message":"The directory does not exist on this machine."});
        for (answer, again) in [("Cancel", false), ("Create directory", true)] {
            form.update(|s, w, cx| s.submit(w, cx));
            let first = created(&commands).expect("the form creates the session");
            assert_eq!(first["form"]["createDirectory"], false);
            form.update(|s, w, cx| s.event(missing.clone(), w, cx));
            assert!(prompts.has_pending_prompt(), "a missing directory asks first");
            form.read(|s, _| assert!(s.message.is_empty(), "the question replaces the error"));
            prompts.simulate_prompt_answer(answer);
            prompts.run_until_parked();
            let retry = created(&commands);
            assert_eq!(retry.is_some(), again, "{answer}");
            if let Some(retry) = retry {
                assert_eq!(retry["form"]["createDirectory"], true);
                assert_eq!(retry["form"]["rootDir"], "~/dev/new-project");
            }
        }
        // The confirmation applied to that request only.
        form.update(|s, w, cx| {
            s.form.busy = false;
            s.submit(w, cx);
        });
        assert_eq!(created(&commands).expect("submitted")["form"]["createDirectory"], false);
        // Something the person did failed: an error window says what. The field the error
        // names is marked, and has the focus once the window closes; editing it clears it.
        let taken = "A session with this name already exists on this machine. Choose another name.";
        form.update(|s, w, cx| {
            s.event(
                json!({"event":"error","window":1,"op":"create","title":"Could not create the session","field":"name","message":taken}),
                w,
                cx,
            );
            assert!(s.message.is_empty(), "the window, not the status bar, reports it");
            assert_eq!(
                s.error_showing,
                Some(("Could not create the session".into(), taken.into()))
            );
            assert_eq!(s.form.field_problem("name", cx).as_deref(), Some(taken));
            assert!(!s.form.busy, "the form can be submitted again");
        });
        assert!(prompts.has_pending_prompt());
        prompts.simulate_prompt_answer("OK");
        prompts.run_until_parked();
        form.update(|s, w, cx| {
            assert!(s.error_showing.is_none());
            assert!(
                s.form.name.read(cx).focus_handle(cx).is_focused(w),
                "the named field has the focus"
            );
            s.form
                .name
                .update(cx, |name, cx| name.set_value_silent("Another project", cx));
            assert!(s.form.field_problem("name", cx).is_none(), "an edit clears the mark");
            // One window at a time, and the same error waiting twice shows once.
            let gone = json!({"event":"error","op":"openSession","title":"Could not open the session","message":"Gone."});
            s.event(gone.clone(), w, cx);
            s.event(gone, w, cx);
            // A launch setting's error opens Launch options to show its field.
            s.form.launch_open = false;
            s.event(
                json!({"event":"error","op":"create","title":"Could not create the session","field":"args","message":"Invalid Bash argument syntax"}),
                w,
                cx,
            );
            assert!(s.form.launch_open);
            assert!(s.form.field_problem("args", cx).is_some());
            assert_eq!(s.errors.len(), 1, "the repeat was dropped");
            // A failure nobody started has no title: the status bar shows it.
            s.event(json!({"event":"error","message":"Could not refresh sessions."}), w, cx);
            assert_eq!(s.message, "Could not refresh sessions.");
        });
        form.draw();
        prompts.simulate_prompt_answer("OK");
        prompts.run_until_parked();
        form.read(|s, _| {
            assert_eq!(
                s.error_showing.as_ref().map(|e| e.0.as_str()),
                Some("Could not create the session")
            )
        });
        prompts.simulate_prompt_answer("OK");
        prompts.run_until_parked();
        assert!(!prompts.has_pending_prompt());
        form.update(|s, w, cx| {
            assert!(s.form.args.read(cx).focus_handle(cx).is_focused(w));
        });
        form.update(|_, w, _| w.remove_window());
        prompts.run_until_parked();
    }
    // The session form's Proxy field: no proxy by default, then one of the machine's.
    {
        let (bridge, commands) = Bridge::recording();
        let mut form = prompts.open_window(move |w, cx| {
            let mut s = Workspace::new(false, w, cx);
            s.bridge = Some(bridge);
            s
        });
        let office = "a".repeat(32);
        form.update(|s, w, cx| {
            let origin = "https://example.com";
            s.create_form(origin.into(), "first".into(), w, cx);
            s.event(
                json!({"event":"targets","origin":origin,"accountId":"first","targets":[{"id":"machine","name":"dev-box"}]}),
                w,
                cx,
            );
            s.event(
                json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":["claude"],"missing":[],"proxies":[{"id":office,"name":"Office"}]}),
                w,
                cx,
            );
            assert_eq!(s.form.proxy, "", "sessions connect directly unless set");
            s.form.name.update(cx, |name, cx| name.set_value_silent("Proxied", cx));
            s.form.set_directory_silent("~/proxied", cx);
            s.form.cancel_directory_lookups(false, cx);
            s.form.proxy = office.clone();
            s.submit(w, cx);
        });
        let created = std::iter::from_fn(|| commands.try_recv().ok())
            .find(|c| c["op"] == "create")
            .expect("the form creates the session");
        assert_eq!(created["form"]["draft"]["proxy"], office);
        form.update(|_, w, _| w.remove_window());
        prompts.run_until_parked();
    }
    // Edit session as the web's: remembered conversations and Start fresh, a Start command
    // that follows the form, Edit source both ways, and a restart prompt.
    {
        let (bridge, commands) = Bridge::recording();
        let mut form = prompts.open_window(move |w, cx| {
            let mut s = Workspace::new(false, w, cx);
            s.bridge = Some(bridge);
            s
        });
        let origin = "https://example.com";
        let asked = |op: &str| {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| c["op"] == op)
                .last()
        };
        form.update(|s, w, cx| {
            s.event(json!({"event":"opened","pane":5,"title":"Billing","server":origin}), w, cx);
            let id = s.remote[&5];
            s.open_edit_session(id, w, cx);
            s.event(
                json!({
                    "event": "sessionSettings", "pane": 5, "origin": origin, "accountId": "first",
                    "target": "machine", "name": "Billing", "tool": "claude", "rootDir": "/work/billing",
                    "conversation": "c2", "delivery": "auto",
                    "draft": {"instructions": "", "model": "opus", "mode": "", "servers": "",
                              "args": "", "env": [], "proxy": ""},
                    "conversations": {"claude": "c2", "codex": "x9"},
                    "remembered": {"claude": ["c2", "c1"], "codex": ["x9"]}
                }),
                w,
                cx,
            );
            assert_eq!(s.form.remembered(), vec!["c2", "c1"], "newest first, for this tool");
        });
        let first = asked("startCommand").expect("the form asks for its Start command");
        assert_eq!(first["pane"], 5);
        assert_eq!(first["tool"], "claude");
        assert_eq!(first["conversation"], "c2");
        assert_eq!(first["draft"]["model"], "opus");
        let seq = first["seq"].as_u64().unwrap();
        form.update(|s, w, cx| {
            s.event(
                json!({"event":"startCommand","pane":5,"seq":seq,"command":"claude --resume c2","note":"Resumes it."}),
                w,
                cx,
            );
            assert_eq!(s.form.start_command, Some(("claude --resume c2".into(), "Resumes it.".into())));
            // Choosing a remembered conversation asks again; the older answer no longer counts.
            s.choose_conversation("c1", cx);
            assert_eq!(s.form.conversation_value(cx), "c1");
            s.event(json!({"event":"startCommand","pane":5,"seq":seq,"command":"stale","note":""}), w, cx);
            assert_eq!(s.form.start_command.as_ref().unwrap().0, "claude --resume c2");
            // Start fresh clears it.
            s.choose_conversation("", cx);
            assert_eq!(s.form.conversation_value(cx), "");
        });
        assert_eq!(asked("startCommand").unwrap()["conversation"], "");
        // Typing in a field it is made of asks again.
        form.update(|s, _, cx| s.form.args.update(cx, |a, cx| a.set_value("--verbose", cx)));
        assert_eq!(asked("startCommand").unwrap()["draft"]["args"], "--verbose");
        // Switching tool says what happens to the earlier tool's conversations.
        form.update(|s, w, cx| {
            s.event(
                json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":["claude","codex"],"missing":[]}),
                w,
                cx,
            );
            s.form.select_tool("codex", cx);
        });
        form.update(|s, _, cx| {
            assert_eq!(s.form.tool, "codex");
            assert_eq!(s.form.conversation_value(cx), "x9");
            assert_eq!(s.form.remembered(), vec!["x9"]);
        });
        assert_eq!(asked("startCommand").unwrap()["tool"], "codex");

        // Edit source: the server words the form as JSON; reading it back fills the form.
        form.update(|s, _, cx| s.toggle_source(cx));
        let wanted = asked("sessionSource").expect("Edit source asks for the document");
        assert_eq!(wanted["form"]["tool"], "codex");
        assert_eq!(wanted["form"]["conversation"], "x9");
        assert_eq!(wanted["form"]["delivery"], "auto");
        let document = r#"{"name":"Billing","tool":"claude","rootDir":"/work/billing","conversation":null}"#;
        form.update(|s, w, cx| {
            s.event(json!({"event":"sessionSource","pane":5,"source":document}), w, cx);
            assert!(s.form.source_open);
            // Saving from Edit source sends the document.
            s.submit(w, cx);
        });
        let saved = asked("saveSession").expect("Save sends the source");
        assert_eq!(saved["source"], document);
        form.update(|s, w, cx| {
            s.event(json!({"event":"error","pane":5,"op":"saveSession","title":"Could not save the session","message":"name is missing","field":"name"}), w, cx);
            assert!(s.form.field_error.is_none(), "the source shows no fields to mark");
        });
        prompts.simulate_prompt_answer("OK");
        prompts.run_until_parked();
        form.update(|s, _, cx| s.toggle_source(cx));
        assert!(asked("readSessionSource").is_some());
        form.update(|s, w, cx| {
            s.event(
                json!({
                    "event": "sessionSourceRead", "pane": 5, "name": "Billing API", "tool": "claude",
                    "rootDir": "/work/api", "conversation": "", "delivery": "manual",
                    "draft": {"instructions": "", "model": "sonnet", "mode": "", "servers": "",
                              "args": "", "env": [{"name": "MODE", "value": "fast"}], "proxy": ""}
                }),
                w,
                cx,
            );
            assert!(!s.form.source_open);
            assert_eq!(s.form.name.read(cx).value(), "Billing API");
            assert_eq!(s.form.directory_value(cx), "/work/api");
            assert_eq!(s.form.tool, "claude");
            assert!(s.form.editing.is_some(), "still editing the same session");
        });
        assert_eq!(asked("startCommand").unwrap()["draft"]["model"], "sonnet");

        // A running session asks to restart; the restart is the coding tool's.
        form.update(|s, w, cx| {
            s.event(
                json!({"event":"sessionSaved","pane":5,"restart":true,"name":"Billing API","tool":"Claude Code",
                       "rootDir":"/work/api","command":"claude --model sonnet","working":true}),
                w,
                cx,
            )
        });
        assert!(prompts.has_pending_prompt(), "a running session asks to restart");
        prompts.simulate_prompt_answer("Close and restart now");
        prompts.run_until_parked();
        assert!(asked("restartSession").is_some());
        form.update(|_, w, _| w.remove_window());
        prompts.run_until_parked();
    }
    // Manage proxies, from the session form's Proxy field: the form's machine on the
    // form's server account. Adding one returns to the form with it chosen.
    {
        let (bridge, commands) = Bridge::recording();
        let mut form = prompts.open_window(move |w, cx| {
            let mut s = Workspace::new(false, w, cx);
            s.bridge = Some(bridge);
            s
        });
        let origin = "https://example.com";
        let asked = |op: &str| {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| c["op"] == op)
                .last()
        };
        let office = "b".repeat(32);
        let defaults = json!({"noProxy": ["localhost", "127.0.0.1", "::1"], "ports": {"http": 3128, "socks5": 1080}});
        form.update(|s, w, cx| {
            s.create_form(origin.into(), "first".into(), w, cx);
            s.event(
                json!({"event":"targets","origin":origin,"accountId":"first","targets":[{"id":"machine","name":"dev-box"}]}),
                w,
                cx,
            );
            s.event(
                json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":["claude"],"missing":[],"proxies":[]}),
                w,
                cx,
            );
            s.open_proxies(w, cx);
            assert!(s.page == Page::Proxies);
            assert_eq!(s.proxies.machine, "dev-box");
        });
        let listed = asked("proxies").expect("the page loads the machine's proxies");
        assert_eq!((listed["origin"].as_str(), listed["accountId"].as_str(), listed["target"].as_str()), (Some(origin), Some("first"), Some("machine")));
        form.update(|s, w, cx| {
            // Another machine's list is not this page's.
            s.event(json!({"event":"proxies","origin":origin,"accountId":"first","target":"other","proxies":[{"id":"x"}],"defaults":defaults}), w, cx);
            assert!(s.proxies.list.is_null());
            s.event(json!({"event":"proxies","origin":origin,"accountId":"first","target":"machine","proxies":[],"defaults":defaults}), w, cx);
            s.add_proxy(w, cx);
            assert_eq!(s.proxies.port.read(cx).value(), "3128");
            assert_eq!(s.proxies.no_proxy.read(cx).value(), "localhost, 127.0.0.1, ::1");
            // A port left at the usual one follows the type.
            s.set_proxy_kind("socks5", cx);
            assert_eq!(s.proxies.port.read(cx).value(), "1080");
            s.proxies.name.update(cx, |i, cx| i.set_value_silent("Office", cx));
            s.proxies.host.update(cx, |i, cx| i.set_value_silent("proxy.example.com", cx));
            s.proxies.username.update(cx, |i, cx| i.set_value_silent("me", cx));
            s.proxies.password.update(cx, |i, cx| i.set_value_silent("secret", cx));
            // Enter saves, as the form's Save does.
            s.submit(w, cx);
            assert!(s.proxies.busy);
        });
        let saved = asked("saveProxy").expect("Add proxy saves the form");
        assert!(saved.get("id").is_none(), "a new proxy");
        assert_eq!(saved["target"], "machine");
        assert_eq!(
            saved["form"],
            json!({"name":"Office","type":"socks5","host":"proxy.example.com","port":"1080","username":"me",
                   "password":"secret","clearPassword":false,"tls":false,"skipTlsVerify":false,
                   "noProxy":"localhost, 127.0.0.1, ::1"})
        );
        let row = json!({"id":office,"name":"Office","type":"socks5","host":"proxy.example.com","port":1080,
                         "username":"me","tls":false,"skipTlsVerify":false,"noProxy":["localhost"],
                         "hasPassword":true,"summary":"socks5://proxy.example.com:1080 · signs in as me"});
        form.update(|s, w, cx| {
            s.event(json!({"event":"proxySaved","origin":origin,"accountId":"first","target":"machine","id":office,"added":true}), w, cx);
            assert!(s.proxies.editor.is_none());
            s.event(json!({"event":"proxies","origin":origin,"accountId":"first","target":"machine","proxies":[row.clone()],"defaults":defaults}), w, cx);
            assert!(!s.proxies.busy);
            assert_eq!(s.form.options["proxies"], json!([{"id":office,"name":"Office"}]), "the form offers it at once");
            // Edit keeps a stored password unless it is removed.
            s.edit_proxy(&row, w, cx);
            assert_eq!(s.proxies.host.read(cx).value(), "proxy.example.com");
            assert_eq!(s.proxies.password.read(cx).value(), "");
            s.proxies.editor.as_mut().unwrap().clear_password = true;
            s.save_proxy(cx);
        });
        let edited = asked("saveProxy").unwrap();
        assert_eq!(edited["id"], office);
        assert_eq!(edited["form"]["clearPassword"], true);
        // A failed save leaves the form open to fix it; the error window says why.
        form.update(|s, w, cx| {
            s.event(json!({"event":"error","op":"saveProxy","title":"Could not save the proxy","message":"Enter a port from 1 to 65535."}), w, cx);
            assert!(!s.proxies.busy);
            assert!(s.proxies.editor.is_some());
        });
        prompts.simulate_prompt_answer("OK");
        prompts.run_until_parked();
        form.update(|s, w, cx| {
            // Esc closes the proxy's form first.
            s.dismiss_page(w, cx);
            assert!(s.proxies.editor.is_none());
            assert!(s.page == Page::Proxies);
            s.test_proxy(office.clone(), "Office".into(), cx);
            assert_eq!(s.proxies.testing.as_deref(), Some(office.as_str()));
        });
        let tested = asked("testProxy").unwrap();
        assert_eq!((tested["id"].as_str(), tested["name"].as_str()), (Some(office.as_str()), Some("Office")));
        form.update(|s, w, cx| {
            s.event(json!({"event":"proxyTested","origin":origin,"accountId":"first","target":"machine","id":office,"message":"Reached captive.apple.com through Office in 80 ms"}), w, cx);
            assert!(s.proxies.testing.is_none());
            s.remove_proxy("c".repeat(32), "Home".into(), w, cx);
        });
        assert!(prompts.has_pending_prompt(), "removing asks first");
        prompts.simulate_prompt_answer("Remove proxy");
        prompts.run_until_parked();
        assert_eq!(asked("removeProxy").unwrap()["id"], "c".repeat(32));
        form.update(|s, w, cx| {
            s.event(json!({"event":"proxies","origin":origin,"accountId":"first","target":"machine","proxies":[row.clone()],"defaults":defaults}), w, cx);
            // Back to the session form, with the proxy added here chosen.
            s.dismiss_page(w, cx);
            assert!(s.page == Page::SessionForm);
            assert_eq!(s.form.proxy, office);
        });

        // Session templates: apply a static template directly, apply a parameterized Liquid
        // template through the FillVariables modal, and save the current form as a template.
        form.update(|s, w, cx| {
            s.event(
                json!({"event":"options","origin":origin,"accountId":"first","target":"machine","tools":["claude","codex"],"missing":[],"proxies":[]}),
                w,
                cx,
            );
            s.refresh_templates(cx);
        });
        assert!(asked("templates").is_some(), "refreshing templates requests templates");
        form.update(|s, w, cx| {
            s.event(
                json!({
                    "event": "templates",
                    "origin": origin,
                    "accountId": "first",
                    "templates": [
                        {
                            "id": "11111111-1111-1111-1111-111111111111",
                            "name": "Static review",
                            "description": "No variables",
                            "fields": {
                                "sessionName": "PR Review",
                                "tool": "codex",
                                "rootDir": "~/dev/static-app",
                                "instructions": "Review carefully",
                                "model": "o3",
                                "contextWindow": "500k",
                                "reasoningEffort": "high",
                                "mode": "",
                                "mcpServers": "",
                                "args": "--verbose",
                                "env": [{ "name": "MODE", "value": "review" }]
                            },
                            "variables": [],
                            "createdAt": "2026-12-29T00:00:00Z",
                            "updatedAt": "2026-12-29T00:00:00Z"
                        },
                        {
                            "id": "22222222-2222-2222-2222-222222222222",
                            "name": "Feature workflow",
                            "description": "Liquid pipes + change-case",
                            "fields": {
                                "sessionName": "{{ name | upcase | truncate: 10 }}",
                                "tool": "claude",
                                "rootDir": "~/dev/{{ repo | kebabCase }}",
                                "instructions": "Implement {{ name | capitalCase }} in {{ repo | pascalCase }}",
                                "model": "",
                                "contextWindow": "",
                                "reasoningEffort": "",
                                "mode": "",
                                "mcpServers": "",
                                "args": "",
                                "env": []
                            },
                            "variables": ["name", "repo"],
                            "createdAt": "2026-12-29T00:00:00Z",
                            "updatedAt": "2026-12-29T00:00:00Z"
                        }
                    ]
                }),
                w,
                cx,
            );
            // Static template fills immediately without opening a modal.
            s.pick_template("11111111-1111-1111-1111-111111111111".into(), w, cx);
            assert!(s.form.template_modal.is_none());
            assert_eq!(s.form.name.read(cx).value(), "PR Review");
            assert_eq!(s.form.directory_value(cx), "~/dev/static-app");
            assert_eq!(s.form.tool, "codex");
            assert!(s.form.launch_open);

            // Parameterized template opens the variable fill modal.
            s.pick_template("22222222-2222-2222-2222-222222222222".into(), w, cx);
            if let Some(session_form::TemplateModal::FillVariables { inputs, .. }) =
                &s.form.template_modal
            {
                assert_eq!(inputs.len(), 2);
                assert_eq!(inputs[0].0, "name");
                assert_eq!(inputs[1].0, "repo");
                inputs[0].1.update(cx, |i, cx| i.set_value_silent("billing refactor", cx));
                inputs[1].1.update(cx, |i, cx| i.set_value_silent("Outpost App", cx));
            } else {
                panic!("expected FillVariables modal");
            }
            s.apply_fill_variables_modal(w, cx);
            assert!(s.form.template_modal.is_none());
            assert_eq!(s.form.name.read(cx).value(), "BILLING...");
            assert_eq!(s.form.directory_value(cx), "~/dev/outpost-app");
            assert_eq!(s.form.tool, "claude");

            // Save as template detects variables from current inputs and sends `saveTemplate`.
            s.form.name.update(cx, |i, cx| i.set_value_silent("{{ ticket | upcase }}", cx));
            s.open_save_template_modal(w, cx);
            if let Some(session_form::TemplateModal::SaveTemplate {
                name,
                variables,
                ..
            }) = &s.form.template_modal
            {
                assert_eq!(variables, &vec!["ticket".to_owned()]);
                name.update(cx, |i, cx| i.set_value_silent("Saved from desktop", cx));
            } else {
                panic!("expected SaveTemplate modal");
            }
            s.submit_save_template_modal(cx);
        });
        let saved_cmd = asked("saveTemplate").expect("saveTemplate command sent");
        assert_eq!(saved_cmd["input"]["name"], "Saved from desktop");
        assert_eq!(saved_cmd["input"]["fields"]["sessionName"], "{{ ticket | upcase }}");
        form.update(|s, w, cx| {
            s.event(
                json!({
                    "event": "templateSaved",
                    "origin": origin,
                    "accountId": "first",
                    "template": {
                        "id": "33333333-3333-3333-3333-333333333333",
                        "name": "Saved from desktop",
                        "description": "",
                        "fields": saved_cmd["input"]["fields"],
                        "variables": ["ticket"],
                        "createdAt": "2026-12-29T00:00:00Z",
                        "updatedAt": "2026-12-29T00:00:00Z"
                    }
                }),
                w,
                cx,
            );
            assert!(s.form.template_modal.is_none());
            assert_eq!(s.form.templates.len(), 3);
            assert_eq!(s.form.templates[0].name, "Saved from desktop");
        });

        form.update(|_, w, _| w.remove_window());
        prompts.run_until_parked();
    }
    // Reopen all tabs from last session: the record keeps each tab's place, name and
    // splits and what each pane shows; reopening rebuilds the tabs in their order, each
    // once its Outpost sessions attached, and reports the sessions it could not reopen.
    {
        let billing = r#"["https://example.com","account","machine","billing"]"#;
        let gone = r#"["https://example.com","account","machine","gone"]"#;
        let (bridge, _) = Bridge::recording();
        let mut first = prompts.open_window(move |w, cx| {
            let mut s = Workspace::new(false, w, cx);
            s.bridge = Some(bridge);
            s
        });
        let record = first.update(|s, w, cx| {
            s.open_local(OpenTarget::NewTab, None, w, cx);
            let top = s.tabs[s.current].active;
            s.open_local(OpenTarget::Split(top, Axis::Down), None, w, cx);
            s.tabs[0].name = "Shells".into();
            s.event(
                json!({"event":"opened","pane":7,"title":"Billing","server":"https://example.com","sessionKey":billing}),
                w,
                cx,
            );
            s.tabs_record(cx)
        });
        let tabs = record["tabs"].as_array().expect("tabs");
        assert_eq!(tabs.len(), 2);
        assert_eq!(record["current"], 1, "the session's tab was showing");
        assert_eq!(tabs[0]["name"], "Shells");
        assert_eq!(tabs[0]["active"], 1, "the lower shell was active");
        assert_eq!(tabs[0]["layout"]["axis"], "down");
        assert!(tabs[0]["layout"]["first"]["pane"]["local"]["shell"].is_string());
        assert_eq!(tabs[1]["layout"]["pane"]["session"], billing);
        assert_eq!(tabs[1]["layout"]["pane"]["title"], "Billing");

        // Saved with the session's tab first, then the shells, then a session that is gone.
        let lost = json!({"name":"","zoom":false,"active":0,"layout":{"pane":{"session":gone,"title":"Gone"}}});
        let last = json!({"current":0,"tabs":[tabs[1].clone(), tabs[0].clone(), lost]});
        first.update(|_, _, cx| {
            cx.set_global(last_session::LastSession {
                windows: Some(vec![last]),
                file: None,
            })
        });
        let (bridge, commands) = Bridge::recording();
        let mut second = prompts.open_window(move |w, cx| {
            let mut s = Workspace::new(false, w, cx);
            s.bridge = Some(bridge);
            s
        });
        second.update(|s, w, cx| {
            assert_eq!(last_session::last_session_tabs(cx), 3);
            s.open_title_bar_menu(point(px(400.), px(20.)), cx);
            assert!(matches!(s.overlay, Some(OverlayMenu::TitleBar(_))));
            s.reopen_last_session(w, cx);
            assert!(s.overlay.is_none());
            assert_eq!(last_session::last_session_tabs(cx), 0, "it reopens once");
            assert!(s.tabs.is_empty(), "tabs wait for the session tab before them");
        });
        let reopens: Vec<Value> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|c| c["op"] == "reopen")
            .collect();
        assert_eq!(reopens.len(), 2);
        assert_eq!(reopens[0]["session"], billing);
        assert_eq!(reopens[1]["session"], gone);
        let slot = |i: usize| reopens[i]["slot"].as_u64().expect("slot");
        second.update(|s, w, cx| {
            s.event(
                json!({"event":"opened","pane":9,"slot":slot(0),"title":"Billing","server":"https://example.com","sessionKey":billing}),
                w,
                cx,
            );
            assert_eq!(s.tabs.len(), 2, "the session's tab, then the shells after it");
            assert_eq!(s.remote.get(&9), Some(&s.tabs[0].active));
            assert_eq!(s.current, 0, "the tab that was showing shows again");
            assert_eq!(s.tabs[1].name, "Shells");
            let Layout::Split { axis, first, second, .. } = &s.tabs[1].layout else {
                panic!("the shells keep their split");
            };
            assert_eq!(*axis, Axis::Down);
            assert_eq!(s.tabs[1].active, second.first(), "the lower shell is active again");
            assert_ne!(first.first(), second.first());
            s.event(
                json!({"event":"error","slot":slot(1),"op":"reopen","message":"Sign in to https://example.com again to reopen this session."}),
                w,
                cx,
            );
            assert_eq!(s.tabs.len(), 2, "a tab whose only session failed is left out");
            let (title, message) = s.error_showing.clone().expect("one window says what failed");
            assert_eq!(title, "Could not reopen every tab");
            assert!(message.starts_with("Gone: Sign in to https://example.com"), "{message}");
            assert!(s.message.is_empty());
        });
        prompts.simulate_prompt_answer("OK");
        prompts.run_until_parked();
        second.update(|s, w, cx| {
            s.reopen_last_session(w, cx);
            assert_eq!(s.tabs.len(), 2, "nothing is left to reopen");
        });
        first.update(|_, w, _| w.remove_window());
        second.update(|_, w, _| w.remove_window());
        prompts.run_until_parked();
    }
    // Files dropped on an Outpost session open a menu: paste their paths on this computer,
    // or upload them to the session's machine, with progress in the pane and Cancel.
    {
        let (bridge, commands) = Bridge::recording();
        let mut window = prompts.open_window(move |w, cx| {
            let mut s = Workspace::new(false, w, cx);
            s.bridge = Some(bridge);
            s
        });
        let pane = window.update(|s, w, cx| {
            s.event(
                json!({"event":"opened","pane":31,"title":"Docs · build-01","server":"https://example.com","sessionKey":"docs"}),
                w,
                cx,
            );
            s.event(
                json!({"event":"connection","pane":31,"state":{"kind":"connected"}}),
                w,
                cx,
            );
            s.tabs[s.current].active
        });
        let dir = std::env::temp_dir().join(format!("outpost-drop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let notes = dir.join("notes.txt");
        let report = dir.join("My Report.pdf");
        std::fs::write(&notes, b"hello").unwrap();
        std::fs::write(&report, vec![7u8; 3000]).unwrap();
        let drop_files = |window: &mut gpui::TestAppWindow<Workspace>, files: Vec<std::path::PathBuf>| {
            window.draw();
            let centre = window.read(|s, _| s.watches[&pane].1.bounds().unwrap().center());
            window.simulate_event(gpui::FileDropEvent::Entered {
                position: centre,
                paths: gpui::ExternalPaths(files.into()),
            });
            window.draw();
            window.simulate_event(gpui::FileDropEvent::Pending { position: centre });
            window.draw();
            window.simulate_event(gpui::FileDropEvent::Submit { position: centre });
        };
        let sent = |op: &str| -> Vec<Value> {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| c["op"] == op && c["pane"] == 31)
                .collect()
        };
        // A drop asks first; Paste types this computer's paths.
        drop_files(&mut window, vec![notes.clone(), report.clone()]);
        window.read(|s, _| {
            assert!(matches!(s.overlay, Some(OverlayMenu::Dropped(p, _)) if p == pane));
            assert_eq!(s.dropped, vec![notes.clone(), report.clone()]);
        });
        let _ = sent("input");
        window.update(|s, w, cx| s.paste_dropped(pane, w, cx));
        let typed: String = sent("input")
            .iter()
            .filter_map(|c| STANDARD.decode(c["data"].as_str()?).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .collect();
        assert_eq!(
            typed,
            format!(
                "{} '{}' ",
                notes.display(),
                report.display()
            )
        );
        window.read(|s, _| assert!(s.overlay.is_none() && s.dropped.is_empty()));
        // Upload sends the files to the session service and shows progress at once.
        drop_files(&mut window, vec![notes.clone(), report.clone()]);
        window.update(|s, w, cx| s.upload_dropped(pane, w, cx));
        let uploads = sent("upload");
        assert_eq!(uploads.len(), 1);
        assert_eq!(
            uploads[0]["files"],
            json!([notes.display().to_string(), report.display().to_string()])
        );
        window.update(|s, w, cx| {
            let upload = s.panes[&pane].read(cx).upload.clone().expect("progress shows at once");
            assert_eq!((upload.count, upload.sent, upload.total), (2, 0, 3005));
            s.event(
                json!({"event":"upload","pane":31,"name":"My Report.pdf","index":1,"count":2,"sent":2005,"total":3005}),
                w,
                cx,
            );
            let upload = s.panes[&pane].read(cx).upload.clone().unwrap();
            assert_eq!((upload.name.as_str(), upload.index, upload.sent), ("My Report.pdf", 1, 2005));
        });
        // While it runs, another drop cannot start a second upload.
        drop_files(&mut window, vec![notes.clone()]);
        window.read(|s, _| assert!(matches!(s.overlay, Some(OverlayMenu::Dropped(..)))));
        window.update(|s, _, cx| {
            s.overlay = None;
            s.dropped.clear();
            cx.notify();
        });
        // Cancel asks the session service to stop; its final report clears the progress.
        window.update(|s, w, cx| {
            s.cancel_upload(pane, cx);
            s.event(json!({"event":"upload","pane":31,"done":true}), w, cx);
            assert!(s.panes[&pane].read(cx).upload.is_none());
        });
        assert_eq!(sent("cancelUpload").len(), 1);
        // Remove all asks first, then removes every file the panel lists.
        let listed = json!([
            {"id":"a".repeat(32),"name":"one.png","size":1,"createdAt":"2026-12-01T00:00:00.000Z","mediaType":"image/png","source":"uploaded"},
            {"id":"b".repeat(32),"name":"two.txt","size":2,"createdAt":"2026-12-01T00:00:00.000Z","mediaType":"application/octet-stream","source":"published"}
        ]);
        window.update(|s, w, cx| {
            s.event(json!({"event":"files","pane":31,"files":listed.clone()}), w, cx);
            s.remove_all_files(pane, w, cx);
        });
        assert!(prompts.has_pending_prompt());
        prompts.simulate_prompt_answer("Cancel");
        prompts.run_until_parked();
        assert!(sent("deleteFiles").is_empty(), "Cancel removes nothing");
        window.update(|s, w, cx| s.remove_all_files(pane, w, cx));
        prompts.simulate_prompt_answer("Remove all");
        prompts.run_until_parked();
        let removed = sent("deleteFiles");
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0]["files"], listed);
        // A folder cannot be uploaded; the menu says why.
        drop_files(&mut window, vec![dir.clone()]);
        window.read(|s, _| assert_eq!(s.dropped, vec![dir.clone()]));
        assert_eq!(
            super::uploads::upload_size(std::slice::from_ref(&dir)),
            Err("Folders cannot be uploaded, only files.".into())
        );
        assert_eq!(super::uploads::upload_size(&[notes.clone(), report.clone()]), Ok(3005));
        std::fs::remove_dir_all(&dir).ok();
        window.update(|_, w, _| w.remove_window());
        prompts.run_until_parked();
    }
    let mut workspace = prompts.open_window(|w, cx| Workspace::new(false, w, cx));
    let (left, right) = workspace.update(|s, w, cx| {
        s.open_local(OpenTarget::NewTab, None, w, cx);
        let left = s.tabs[s.current].active;
        s.open_local(OpenTarget::Split(left, Axis::Across), None, w, cx);
        (left, s.tabs[s.current].active)
    });
    let header_control =
        |workspace: &mut gpui::TestAppWindow<Workspace>, pane: Id, from_right: f32| {
            workspace.draw();
            workspace.read(|s, _| {
                let bounds = s.watches[&pane].1.bounds().unwrap();
                point(bounds.right() - px(from_right), bounds.top() + px(14.))
            })
        };
    let title = header_control(&mut workspace, left, 130.);
    workspace.simulate_click(title, MouseButton::Left);
    workspace.update(|s, w, cx| assert!(s.panes[&left].read(cx).focus.is_focused(w)));
    let tab = workspace.read(|s, _| s.drag.strip.bounds_for_item(0).unwrap().center());
    workspace.simulate_click(tab, MouseButton::Left);
    workspace.update(|s, w, cx| assert!(s.panes[&left].read(cx).focus.is_focused(w)));
    let zoom = header_control(&mut workspace, left, 65.);
    workspace.simulate_click(zoom, MouseButton::Left);
    workspace.read(|s, _| {
        assert!(s.tabs[0].zoom);
        assert_eq!(s.tabs[0].active, left);
        assert!(s.drag.gesture.is_none());
    });
    let restore = header_control(&mut workspace, left, 65.);
    workspace.simulate_click(restore, MouseButton::Left);
    assert!(!workspace.read(|s, _| s.tabs[0].zoom));
    let options = header_control(&mut workspace, right, 40.);
    workspace.simulate_click(options, MouseButton::Left);
    assert_eq!(
        workspace.read(|s, _| s.overlay),
        Some(OverlayMenu::Pane(right))
    );
    workspace.draw();
    workspace.simulate_keystroke("escape");
    assert_eq!(workspace.read(|s, _| s.overlay), None);

    // Terminal bell lifecycle on normal shells:
    // 1) Active pane bell auto-hides after 2 seconds.
    workspace.update(|_, w, _| w.activate_window());
    prompts.run_until_parked();
    workspace.update(|s, _, cx| {
        s.panes[&right].update(cx, |p, cx| p.feed(b"\x07", cx));
        assert!(s.panes[&right].read(cx).bell);
    });
    prompts
        .background_executor()
        .advance_clock(Duration::from_millis(1500));
    prompts.run_until_parked();
    assert!(workspace.read(|s, cx| s.panes[&right].read(cx).bell));
    prompts
        .background_executor()
        .advance_clock(Duration::from_millis(600));
    prompts.run_until_parked();
    assert!(!workspace.read(|s, cx| s.panes[&right].read(cx).bell));

    // 2) Active pane bell clears immediately on typing.
    workspace.update(|s, _, cx| {
        s.panes[&right].update(cx, |p, cx| p.feed(b"\x07", cx));
        assert!(s.panes[&right].read(cx).bell);
    });
    workspace.simulate_keystroke("a");
    assert!(!workspace.read(|s, cx| s.panes[&right].read(cx).bell));

    // 3) Bell fired while active clears immediately when switching away (no stale alert).
    workspace.update(|s, w, cx| {
        s.panes[&right].update(cx, |p, cx| p.feed(b"\x07", cx));
        assert!(s.panes[&right].read(cx).bell);
        s.select(left, w, cx);
    });
    prompts.run_until_parked();
    assert!(!workspace.read(|s, cx| s.panes[&right].read(cx).bell));

    // 4) Background pane bell persists indefinitely while unfocused, survives a brief flick,
    //    and auto-hides 2 seconds after the pane stays active.
    workspace.update(|s, _, cx| {
        s.panes[&right].update(cx, |p, cx| p.feed(b"\x07", cx));
        assert!(s.panes[&right].read(cx).bell);
    });
    prompts
        .background_executor()
        .advance_clock(Duration::from_secs(10));
    prompts.run_until_parked();
    assert!(workspace.read(|s, cx| s.panes[&right].read(cx).bell));
    workspace.update(|s, w, cx| s.select(right, w, cx));
    prompts.run_until_parked();
    prompts
        .background_executor()
        .advance_clock(Duration::from_millis(500));
    prompts.run_until_parked();
    workspace.update(|s, w, cx| s.select(left, w, cx));
    prompts.run_until_parked();
    prompts
        .background_executor()
        .advance_clock(Duration::from_secs(5));
    prompts.run_until_parked();
    assert!(workspace.read(|s, cx| s.panes[&right].read(cx).bell));
    workspace.update(|s, w, cx| s.select(right, w, cx));
    prompts.run_until_parked();
    prompts
        .background_executor()
        .advance_clock(Duration::from_millis(2100));
    prompts.run_until_parked();
    assert!(!workspace.read(|s, cx| s.panes[&right].read(cx).bell));

    // Switch picker orders open panes by most recently focused first.
    workspace.update(|s, w, cx| {
        s.show(Page::Switch, w, cx);
        let items = s.picker_items(cx);
        assert!(matches!(items[0], picker::PickerItem::OpenPane(id) if id == right));
        assert!(matches!(items[1], picker::PickerItem::OpenPane(id) if id == left));
        s.select(left, w, cx);
        s.show(Page::Switch, w, cx);
        let items = s.picker_items(cx);
        assert!(matches!(items[0], picker::PickerItem::OpenPane(id) if id == left));
        assert!(matches!(items[1], picker::PickerItem::OpenPane(id) if id == right));
        s.select(right, w, cx);

        // Local pane supports OSC 7501 Program Status and OSC 7770 SSH bridge lifecycle.
        let local_pane = s.panes[&right].clone();
        local_pane.update(cx, |p, cx| {
            assert!(!p.can_paste_image());
            p.feed(
                b"\x1b]7501;state=working:progress=60:title=QnVpbGRpbmc=\x1b\\",
                cx,
            );
            assert_eq!(p.activity, "working");
            assert_eq!(p.activity_progress, Some(60));
            assert_eq!(
                panes::pane_activity_state(p),
                Some(ActivityState::Working)
            );
            assert_eq!(
                panes::pane_status_label(p),
                "Local terminal · Working · 60% · Building"
            );
            // `done` latches across a subsequent `idle` report.
            p.feed(b"\x1b]7501;state=done\x1b\\\x1b]7501;state=idle\x1b\\", cx);
            assert_eq!(p.activity, "finished");
            assert_eq!(
                panes::pane_activity_state(p),
                Some(ActivityState::Attention)
            );
            // SSH bridge `ready` activates image paste; `shell` clears both paste and activity.
            p.feed(
                b"\x1b]7770;outpost;ssh;eyJ2IjoxLCJ0IjoicmVhZHkiLCJzZXNzaW9uIjoibm9uY2UxIiwidG9vbCI6ImNsYXVkZSIsImNsaXBib2FyZCI6dHJ1ZX0\x07",
                cx,
            );
            assert!(p.can_paste_image());
            p.feed(b"\x1b]7770;outpost;ssh;eyJ2IjoxLCJ0Ijoic2hlbGwifQ\x07", cx);
            assert!(!p.can_paste_image());
            assert!(p.activity.is_empty());
        });
    });

    // Closing an inactive pane must neither arm a drag nor close the selected sibling.
    let close = header_control(&mut workspace, left, 15.);
    workspace.simulate_mouse_down(close, MouseButton::Left);
    workspace.read(|s, _| {
        assert!(s.drag.gesture.is_none());
        assert_eq!(s.tabs[0].active, right);
    });
    workspace.simulate_mouse_up(close, MouseButton::Left);
    assert!(prompts.has_pending_prompt());
    prompts.simulate_prompt_answer("Cancel");
    prompts.run_until_parked();
    assert_eq!(workspace.read(|s, _| s.panes.len()), 2);
    workspace.update(|s, w, cx| assert!(s.panes[&right].read(cx).focus.is_focused(w)));
    workspace.draw();
    workspace.simulate_click(close, MouseButton::Left);
    prompts.simulate_prompt_answer("Close pane");
    prompts.run_until_parked();
    workspace.update(|s, w, cx| {
        assert!(matches!(s.tabs[0].layout, Layout::Pane(id) if id == right));
        assert_eq!(s.tabs[0].active, right);
        assert!(!s.request_window_close(w, cx));
    });
    prompts.simulate_prompt_answer("Cancel");
    prompts.run_until_parked();
    let arrival = workspace.update(|s, w, cx| {
        assert_eq!(s.panes.len(), 1);
        assert!(!s.close_pending);
        assert!(!s.request_window_close(w, cx));
        s.local(None, w, cx);
        assert!(!s.request_window_close(w, cx));
        s.tabs[s.current].active
    });
    prompts.simulate_prompt_answer("Close window");
    prompts.run_until_parked();
    assert!(!prompts.has_pending_prompt());
    workspace.update(|s, w, cx| {
        assert_eq!(s.panes.keys().copied().collect::<Vec<_>>(), vec![arrival]);
        s.close(arrival, w, cx);
    });
    prompts.simulate_prompt_answer("Close pane");
    prompts.run_until_parked();
    assert!(prompts.read(|cx| cx.windows().is_empty()));
    Ok(())
}

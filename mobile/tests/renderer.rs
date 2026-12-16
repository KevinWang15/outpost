//! Headless Metal on macOS and WGPU on Linux.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() {
    use gpui::{prelude::*, *};
    use outpost_mobile::ui::Phone;
    use std::sync::Arc;
    let mut test = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui::icons::LucideAssetSource::new()),
        gpui_platform::current_headless_renderer,
    );
    test.update(outpost_mobile::ui::init);
    outpost_mobile::ui::exercise_alerts(&mut test);
    outpost_mobile::ui::exercise_editor(&mut test);
    // The last size simulates the area above a landscape phone keyboard.
    for (width, height) in [(390., 750.), (320., 560.), (750., 320.), (700., 228.)] {
        let window = test
            .open_window(size(px(width), px(height)), |w, cx| {
                cx.new(|cx| Phone::new(outpost_mobile::replay::Example::Compact, w, cx))
            })
            .unwrap();
        let capture = |test: &mut HeadlessAppContext, name: &str| {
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
        let before = capture(&mut test, "terminal");
        let scale = before.width() as f32 / width;
        // Terminal content may contain arbitrary ANSI colors, images or emoji.
        // Every pixel of app-owned chrome must remain neutral, even in the
        // selected width switch and the active Compose button.
        let assert_neutral_chrome = |frame: &image::RgbaImage, has_header: bool| {
            let header = if has_header { 62.0 } else { 0.0 };
            assert!(
                frame.enumerate_pixels().all(|(_, y, p)| {
                    let y = y as f32 / scale;
                    (header..height - 60.).contains(&y)
                        || p[0].abs_diff(p[1]) <= 4 && p[0].abs_diff(p[2]) <= 4
                }),
                "unexpected accent color at {width} × {height}"
            );
        };
        assert_neutral_chrome(&before, true);
        // Ensure the neutral terminal body contains substantial readable text.
        assert!(
            before
                .enumerate_pixels()
                .filter(|(_, y, c)| {
                    (80.0..height - 60.).contains(&(*y as f32 / scale))
                        && c[0] > 155
                        && c[0].abs_diff(c[1]) < 5
                        && c[0].abs_diff(c[2]) < 5
                })
                .count()
                > 100
        );
        // Start with raw touch events so GPUI recognizes both taps and pans.
        let next_touch = std::cell::Cell::new(0);
        let gesture = |test: &mut HeadlessAppContext, x: f32, y: f32, dx: f32| {
            let id = TouchId(next_touch.get());
            next_touch.set(id.0 + 1);
            test.update_window(window.into(), |_, w, cx| {
                let mut send = |phase, offset| {
                    w.dispatch_event(
                        PlatformInput::Touch(TouchEvent {
                            id,
                            phase,
                            position: point(px(x + offset), px(y)),
                            ..Default::default()
                        }),
                        cx,
                    );
                };
                send(TouchPhase::Started, 0.);
                if dx != 0. {
                    send(TouchPhase::Moved, dx / 3.);
                    send(TouchPhase::Moved, dx);
                }
                send(TouchPhase::Ended, dx);
            })
            .unwrap();
        };
        let tap = |test: &mut HeadlessAppContext, x, y| gesture(test, x, y, 0.);
        // A stationary tap in the grid opens the same local editor as Compose.
        tap(&mut test, width / 2., height / 2.);
        let editor = capture(&mut test, "compose");
        // The keyboard hides the header on a short landscape surface.
        assert_neutral_chrome(&editor, height > 260.);
        assert!(before != editor);
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                let editor = s.draft_editor();
                assert!(editor.read(cx).focus_handle(cx).is_focused(w));
                editor.update(cx, |edit, cx| {
                    edit.replace_and_mark_text_in_range(None, "ni", Some(2..2), w, cx);
                });
            });
        })
        .unwrap();
        // A second tap requests focus again without cancelling Pinyin composition.
        tap(&mut test, width / 2., height / 2.);
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Phone>().unwrap().update(cx, |s, cx| {
                s.draft_editor().update(cx, |edit, cx| {
                    assert_eq!(edit.marked_text_range(w, cx), Some(0..2));
                    edit.replace_and_mark_text_in_range(None, "nihao", Some(5..5), w, cx);
                    assert_eq!(edit.marked_text_range(w, cx), Some(0..5));
                    edit.replace_text_in_range(None, "你好", w, cx);
                    assert_eq!(edit.marked_text_range(w, cx), None);
                    edit.replace_text_in_range(None, "\n🦀", w, cx);
                    assert_eq!(edit.text_length_utf16(w, cx), Some(5));
                    assert_eq!(edit.value(), "你好\n🦀");
                    assert_eq!(edit.selected_text_range(false, w, cx).unwrap().range, 5..5);
                });
            });
        })
        .unwrap();
        let composed = capture(&mut test, "draft");
        assert!(composed != editor);
        tap(&mut test, width - 50., height - 30.);
        let closed = capture(&mut test, "closed");
        assert!(
            closed == before,
            "the draft must not be written to the terminal"
        );

        tap(&mut test, width - 55., height - 30.);
        capture(&mut test, "reopened");
        test.update_window(window.into(), |root, w, cx| {
            let phone = root.downcast::<Phone>().unwrap();
            let editor = phone.read(cx).draft_editor().read(cx);
            assert!(editor.focus_handle(cx).is_focused(w));
            assert_eq!(editor.value(), "你好\n🦀");
        })
        .unwrap();
        tap(&mut test, width - 50., height - 30.);
        capture(&mut test, "hidden");

        if width == 390. {
            // GPUI delivers a tap that interrupts momentum as two scroll
            // events with zero movement, even when it targets the toolbar.
            let scroll_at = |test: &mut HeadlessAppContext, y, phase, dy| {
                test.update_window(window.into(), |_, w, cx| {
                    w.dispatch_event(
                        PlatformInput::Scroll(ScrollEvent {
                            position: point(px(width - 55.), px(y)),
                            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                            modifiers: Modifiers::default(),
                            touch_phase: phase,
                            source: ScrollSource::Touch,
                        }),
                        cx,
                    );
                })
                .unwrap();
            };
            // Catching a moving terminal stops the scroll without opening
            // the keyboard. The explicit Compose button still accepts taps.
            scroll_at(&mut test, height / 2., TouchPhase::Started, 0.);
            scroll_at(&mut test, height / 2., TouchPhase::Ended, 0.);
            assert!(capture(&mut test, "stop-scroll") == before);
            let scroll = |test: &mut HeadlessAppContext, phase, dy| {
                scroll_at(test, height - 30., phase, dy);
            };
            scroll(&mut test, TouchPhase::Started, 0.);
            scroll(&mut test, TouchPhase::Moved, 15.);
            scroll(&mut test, TouchPhase::Ended, 0.);
            assert!(capture(&mut test, "drag-over-button") == before);
            scroll(&mut test, TouchPhase::Started, 0.);
            scroll(&mut test, TouchPhase::Ended, 0.);
            assert!(capture(&mut test, "tap-during-scroll") != before);
            tap(&mut test, width - 50., height - 30.);
            assert!(capture(&mut test, "dismiss-after-scroll") == before);

            tap(&mut test, width - 136., 30.);
            let copying = capture(&mut test, "copy");
            assert!(copying != before);
            assert_neutral_chrome(&copying, true);
            // Select a word on the result line of the bottom-aligned recording.
            tap(&mut test, 40., height - 96.);
            let selection = capture(&mut test, "selection");
            assert!(selection != copying);
            tap(&mut test, 28., height - 30.);
            assert!(capture(&mut test, "copy-closed") == before);
        }

        // The entire wide recording fits by default, even after a replay.
        tap(&mut test, width - 40., 34.);
        let checkpoint = capture(&mut test, "checkpoint");
        test.advance_clock(std::time::Duration::from_secs(6));
        let wide = capture(&mut test, "wide");
        assert!(wide != before && wide != checkpoint);
        tap(&mut test, 32., height - 30.);
        let restarted = capture(&mut test, "restarted");
        assert!(restarted == checkpoint);
        test.advance_clock(std::time::Duration::from_secs(6));
        assert!(capture(&mut test, "finished") == wide);

        let center = width / 2. - if width < 340. { 4. } else { 34. };
        let zoom_in = |test: &mut HeadlessAppContext| {
            for _ in 0..6 {
                tap(test, center + 53., height - 30.);
                test.run_until_parked();
            }
            capture(test, "zoomed")
        };
        let zoomed = zoom_in(&mut test);
        assert!(
            zoomed != wide,
            "zoom should magnify even a very wide terminal"
        );
        tap(&mut test, center, height - 30.);
        assert!(capture(&mut test, "fit") == wide);
        assert!(zoom_in(&mut test) == zoomed);

        // A new touch during a fling stops momentum. Exercise swipes last.
        gesture(&mut test, width - 30., height / 2., 60. - width);
        let panned = capture(&mut test, "panned");
        assert!(panned != zoomed, "the zoomed recording must pan");
        test.update_window(window.into(), |root, w, cx| {
            let phone = root.downcast::<Phone>().unwrap();
            let editor = phone.read(cx).draft_editor().read(cx);
            assert!(
                !editor.focus_handle(cx).is_focused(w),
                "a swipe must not open the keyboard"
            );
        })
        .unwrap();
        gesture(&mut test, 20., height / 2., width - 40.);
        assert!(capture(&mut test, "returned") == zoomed);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {}

use super::*;
use crate::prefs::{Preferences, ShellProfile};
use std::path::Path;

/// Capture deterministic, high-DPI GPUI screenshots of Outpost Desktop for the
/// onboarding guide. Runs cleanly inside a Linux GUI container (Xvfb + Mesa
/// lavapipe Vulkan) via `gpui_platform::current_headless_renderer`.
pub fn capture_onboarding_screenshots(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;

    let mut test = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui::icons::LucideAssetSource::new()),
        gpui_platform::current_headless_renderer,
    );

    let shell_profile = ShellProfile {
        id: "zsh".into(),
        name: "Local shell (zsh)".into(),
        executable: "/bin/sh".into(),
        args: vec![],
    };

    test.update(|cx| {
        crate::init(cx);
        cx.set_global(crate::hub::Hub {
            bridge: None,
            prefs: Some(Preferences {
                sound: false,
                profiles: vec![shell_profile],
                ..Default::default()
            }),
            accounts: Value::Null,
            error: String::new(),
        });
    });

    let (bridge, _commands) = Bridge::recording();
    let window = test.open_window(size(px(1120.), px(720.)), |w, cx| {
        cx.new(|cx| {
            let mut ws = Workspace::new(false, w, cx);
            ws.bridge = Some(bridge);
            // The headless window has no macOS window buttons to make room for.
            ws.traffic_lights = false;
            ws
        })
    })?;

    let draw = |test: &mut HeadlessAppContext| -> anyhow::Result<()> {
        test.run_until_parked();
        test.update_window(window.into(), |_, w, cx| {
            w.draw(cx).clear(cx);
        })?;
        Ok(())
    };

    let save = |test: &mut HeadlessAppContext, filename: &str| -> anyhow::Result<()> {
        draw(test)?;
        test.capture_screenshot(window.into())?
            .save(dir.join(filename))?;
        Ok(())
    };

    let server = "https://outpost.example.com";

    // 1. Connect a server (Home screen before sign-in, with server URL filled in)
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.accounts = json!({
                "accounts": [],
                "recent": [],
                "sessions": [],
                "signIns": []
            });
            s.show(Page::Home, w, cx);
            s.address
                .update(cx, |input, cx| input.set_value_silent(server, cx));
            cx.notify();
        });
    })?;
    save(&mut test, "desktop-connect-server.png")?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as f64;
    // 2. Connected server & recent sessions on Home screen
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.accounts = json!({
                "accounts": [{
                    "origin": server,
                    "account": { "id": "acct-dev", "name": "dev" },
                    "status": "connected",
                    "expiresAt": now + 30. * 86_400_000. - 60_000.,
                    "canCreate": true
                }],
                "recent": [
                    {
                        "id": "sess-billing",
                        "title": "Billing API refactor · Workstation",
                        "server": server,
                        "tool": "claude",
                        "lastConnectedAt": now - 4. * 60_000.
                    },
                    {
                        "id": "sess-rate-limit",
                        "title": "API rate limiter · Workstation",
                        "server": server,
                        "tool": "codex",
                        "lastConnectedAt": now - 95. * 60_000.
                    },
                    {
                        "id": "sess-release",
                        "title": "Release checklist · GPU Box",
                        "server": server,
                        "tool": "kimi",
                        "lastConnectedAt": now - 1560. * 60_000.
                    }
                ],
                "sessions": [
                    {
                        "id": "sess-billing",
                        "title": "Billing API refactor · Workstation",
                        "server": server,
                        "detail": "claude · ~/projects/billing-api · running",
                        "tool": "claude"
                    },
                    {
                        "id": "sess-rate-limit",
                        "title": "API rate limiter · Workstation",
                        "server": server,
                        "detail": "codex · ~/projects/api-gateway · running",
                        "tool": "codex"
                    },
                    {
                        "id": "sess-release",
                        "title": "Release checklist · GPU Box",
                        "server": server,
                        "detail": "kimi · ~/projects/docs · idle",
                        "tool": "kimi"
                    },
                    {
                        "id": "sess-refactor",
                        "title": "Frontend router cleanup · Workstation",
                        "server": server,
                        "detail": "antigravity · ~/projects/web-app · running",
                        "tool": "antigravity"
                    }
                ],
                "signIns": []
            });
            s.address
                .update(cx, |input, cx| input.set_value_silent("", cx));
            s.show(Page::Home, w, cx);
            cx.notify();
        });
    })?;
    save(&mut test, "desktop-connected.png")?;

    // 3. Create a new AI coding session directly inside Outpost Desktop
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.create_form(server.into(), "acct-dev".into(), w, cx);
            s.event(
                json!({
                    "event": "targets",
                    "origin": server,
                    "accountId": "acct-dev",
                    "targets": [
                        { "id": "m1", "name": "Workstation" },
                        { "id": "m2", "name": "GPU Box" }
                    ]
                }),
                w,
                cx,
            );
            s.event(
                json!({
                    "event": "options",
                    "origin": server,
                    "accountId": "acct-dev",
                    "target": "m1",
                    "tools": ["claude", "codex", "kimi", "antigravity"],
                    "missing": []
                }),
                w,
                cx,
            );
            s.form.select_tool("claude", cx);
            s.form.name.update(cx, |name, cx| {
                name.set_value_silent("Billing API refactor", cx)
            });
            s.form.set_directory_silent("~/projects/billing-api", cx);
            cx.notify();
        });
    })?;
    save(&mut test, "desktop-create-session.png")?;

    // 4. Split-pane live terminal workspace with two AI coding sessions side by side
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.show(Page::Terminal, w, cx);
            // Open first remote session (Claude Code) in Tab 1
            s.event(
                json!({
                    "event": "opened",
                    "pane": 1,
                    "title": "Billing API refactor · Workstation",
                    "server": server,
                    "tool": "claude",
                    "sessionKey": "sess-billing"
                }),
                w,
                cx,
            );
            s.event(
                json!({
                    "event": "connection",
                    "pane": 1,
                    "state": { "kind": "connected" }
                }),
                w,
                cx,
            );
            s.event(
                json!({
                    "event": "activity",
                    "pane": 1,
                    "activity": { "state": "working", "detail": "Updating invoice webhook tests" }
                }),
                w,
                cx,
            );

            // Split side by side and open second remote session (Codex)
            let left_id = *s.remote.get(&1).expect("pane 1");
            s.split_at = Some((left_id, Axis::Across));
            s.event(
                json!({
                    "event": "opened",
                    "pane": 2,
                    "title": "API rate limiter · Workstation",
                    "server": server,
                    "tool": "codex",
                    "sessionKey": "sess-rate-limit"
                }),
                w,
                cx,
            );
            s.event(
                json!({
                    "event": "connection",
                    "pane": 2,
                    "state": { "kind": "connected" }
                }),
                w,
                cx,
            );
            s.event(
                json!({
                    "event": "activity",
                    "pane": 2,
                    "activity": { "state": "finished" }
                }),
                w,
                cx,
            );

            // Open a second tab so the tab bar demonstrates multi-tab workflow
            s.event(
                json!({
                    "event": "opened",
                    "pane": 3,
                    "title": "Release checklist · GPU Box",
                    "server": server,
                    "tool": "kimi",
                    "sessionKey": "sess-release"
                }),
                w,
                cx,
            );
            s.event(
                json!({
                    "event": "connection",
                    "pane": 3,
                    "state": { "kind": "connected" }
                }),
                w,
                cx,
            );

            // Focus back on Tab 1 (left pane)
            s.select(left_id, w, cx);
        });
    })?;
    draw(&mut test)?;

    // Feed crisp realistic ANSI terminal output into both split panes
    test.update_window(window.into(), |root, _w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            let left_id = *s.remote.get(&1).expect("pane 1");
            let right_id = *s.remote.get(&2).expect("pane 2");

            if let Some(p) = s.panes.get(&left_id) {
                p.update(cx, |p, cx| {
                    p.reset(64, 34);
                    p.grid_visible = true;
                    let output = concat!(
                        "\x1b[?25l\r\n",
                        "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/projects/billing-api\x1b[0m\r\n",
                        "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                        "  \x1b[1;37m> Refactor webhook retries to use idempotency keys\x1b[0m\r\n\r\n",
                        "  \x1b[32m●\x1b[0m \x1b[1mRead\x1b[0m \x1b[36msrc/billing/webhooks.ts\x1b[0m \x1b[90m(142 lines)\x1b[0m\r\n",
                        "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/billing/webhooks.ts\x1b[0m \x1b[32m+34\x1b[0m \x1b[31m-11\x1b[0m\r\n",
                        "    \x1b[90m48\x1b[0m \x1b[32m+ const key = event.idempotencyKey ?? event.id\x1b[0m\r\n",
                        "    \x1b[90m49\x1b[0m \x1b[32m+ if (await store.seen(key)) return skipped()\x1b[0m\r\n",
                        "    \x1b[90m50\x1b[0m \x1b[32m+ await store.record(key, event.receivedAt)\x1b[0m\r\n\r\n",
                        "  \x1b[34m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mnpm test -- webhooks.test.ts\x1b[0m\r\n",
                        "    \x1b[32m✔\x1b[0m deduplicates retried invoice.paid events \x1b[90m(18ms)\x1b[0m\r\n",
                        "    \x1b[32m✔\x1b[0m preserves delivery order on burst retries \x1b[90m(24ms)\x1b[0m\r\n",
                        "    \x1b[36m⠋\x1b[0m Running integration suite…"
                    );
                    p.feed(output.as_bytes(), cx);
                });
            }

            if let Some(p) = s.panes.get(&right_id) {
                p.update(cx, |p, cx| {
                    p.reset(64, 34);
                    p.grid_visible = true;
                    let output = concat!(
                        "\r\n",
                        "  \x1b[1;38;5;75mOpenAI Codex\x1b[0m \x1b[90m· ~/projects/api-gateway\x1b[0m\r\n",
                        "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                        "  \x1b[1;37m> Add sliding-window rate limits per API token\x1b[0m\r\n\r\n",
                        "  \x1b[32m✓\x1b[0m Updated \x1b[36msrc/middleware/rateLimit.ts\x1b[0m\r\n",
                        "  \x1b[32m✓\x1b[0m Added \x1b[36mtests/rateLimit.test.ts\x1b[0m \x1b[90m(6 passing)\x1b[0m\r\n\r\n",
                        "  All 6 rate-limit tests pass with Redis fallback.\r\n",
                        "  Ready for review. Press \x1b[1mEnter\x1b[0m to continue.\r\n\r\n",
                        "  \x1b[38;5;75m❯\x1b[0m "
                    );
                    p.feed(output.as_bytes(), cx);
                });
            }
        });
    })?;
    save(&mut test, "desktop-split-workspace.png")?;

    // 5. Outpost sessions picker (showing open & remote sessions across machines)
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.show(Page::Choose, w, cx);
            cx.notify();
        });
    })?;
    save(&mut test, "desktop-session-picker.png")?;

    // 6. One app, every server: a local server for work and a hosted one for home.
    let local = "http://127.0.0.1:6620";
    let session = |id: &str, name: &str, machine: &str, origin: &str, tool: &str, dir: &str| {
        json!({
            "id": id,
            "title": format!("{name} · {machine}"),
            "server": origin,
            "detail": format!("{tool} · {dir} · running"),
            "tool": tool,
        })
    };
    let recent = |id: &str, name: &str, machine: &str, origin: &str, tool: &str, minutes: f64| {
        json!({
            "id": id,
            "title": format!("{name} · {machine}"),
            "machine": machine,
            "server": origin,
            "tool": tool,
            "lastConnectedAt": now - minutes * 60_000.,
        })
    };
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.accounts = json!({
                "accounts": [
                    {
                        "origin": local,
                        "account": { "id": "local", "name": "Local workspace" },
                        "status": "connected",
                        "expiresAt": now + 30. * 86_400_000. - 60_000.,
                        "canCreate": true
                    },
                    {
                        "origin": server,
                        "account": { "id": "acct-dev", "name": "dev" },
                        "status": "connected",
                        "expiresAt": now + 30. * 86_400_000. - 60_000.,
                        "canCreate": true
                    }
                ],
                "recent": [
                    recent("w-payments", "Payments migration", "build-01", local, "claude", 3.),
                    recent("h-docs", "Open-source docs", "Home workstation", server, "codex", 21.),
                    recent("w-indexer", "Search indexer", "gpu-02", local, "kimi", 130.),
                    recent("h-router", "Router cleanup", "Home workstation", server, "antigravity", 1500.)
                ],
                "sessions": [
                    session("w-payments", "Payments migration", "build-01", local, "claude", "~/src/payments"),
                    session("w-indexer", "Search indexer", "gpu-02", local, "kimi", "~/src/search"),
                    session("w-release", "Release checklist", "build-01", local, "codex", "~/src/release"),
                    session("h-docs", "Open-source docs", "Home workstation", server, "codex", "~/oss/docs"),
                    session("h-router", "Router cleanup", "Home workstation", server, "antigravity", "~/oss/router")
                ],
                "signIns": []
            });
            // The window now shows one session from each server, side by side.
            for id in s.panes.keys().copied().collect::<Vec<_>>() {
                s.remove_pane(id);
            }
            s.show(Page::Terminal, w, cx);
            let open = |s: &mut Workspace, n: u64, title: &str, origin: &str, tool: &str, key: &str, w: &mut Window, cx: &mut Context<Workspace>| {
                s.event(
                    json!({"event": "opened", "pane": n, "title": title, "server": origin, "tool": tool, "sessionKey": key}),
                    w,
                    cx,
                );
                s.event(json!({"event": "connection", "pane": n, "state": { "kind": "connected" }}), w, cx);
                *s.remote.get(&n).expect("opened pane")
            };
            let work = open(s, 11, "Payments migration · build-01", local, "claude", "w-payments", w, cx);
            s.split_at = Some((work, Axis::Across));
            let home = open(s, 12, "Open-source docs · Home workstation", server, "codex", "h-docs", w, cx);
            s.event(
                json!({"event": "activity", "pane": 11, "activity": { "state": "working", "detail": "Running the migration tests" }}),
                w,
                cx,
            );
            for (id, output) in [
                (
                    work,
                    concat!(
                        "\x1b[?25l\r\n",
                        "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/src/payments\x1b[0m\r\n",
                        "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                        "  \x1b[1;37m> Move ledger writes to the new payments schema\x1b[0m\r\n\r\n",
                        "  \x1b[32m●\x1b[0m \x1b[1mRead\x1b[0m \x1b[36mmigrations/0042_ledger.sql\x1b[0m\r\n",
                        "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/ledger/writer.ts\x1b[0m \x1b[32m+51\x1b[0m \x1b[31m-19\x1b[0m\r\n",
                        "  \x1b[34m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mmake test-migrations\x1b[0m\r\n",
                        "    \x1b[32m✔\x1b[0m ledger rows keep their order \x1b[90m(41ms)\x1b[0m\r\n",
                        "    \x1b[36m⠋\x1b[0m Running against the staging snapshot…"
                    ),
                ),
                (
                    home,
                    concat!(
                        "\r\n",
                        "  \x1b[1;38;5;75mOpenAI Codex\x1b[0m \x1b[90m· ~/oss/docs\x1b[0m\r\n",
                        "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                        "  \x1b[1;37m> Rewrite the getting started guide\x1b[0m\r\n\r\n",
                        "  \x1b[32m✓\x1b[0m Updated \x1b[36mdocs/getting-started.md\x1b[0m\r\n",
                        "  \x1b[32m✓\x1b[0m Checked every link \x1b[90m(38 links)\x1b[0m\r\n\r\n",
                        "  Ready for review. Press \x1b[1mEnter\x1b[0m to continue.\r\n\r\n",
                        "  \x1b[38;5;75m❯\x1b[0m "
                    ),
                ),
            ] {
                if let Some(p) = s.panes.get(&id) {
                    p.update(cx, |p, cx| {
                        p.reset(64, 34);
                        p.grid_visible = true;
                        p.feed(output.as_bytes(), cx);
                    });
                }
            }
            cx.notify();
        });
    })?;
    save(&mut test, "desktop-two-servers-split.png")?;
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.show(Page::Home, w, cx);
            cx.notify();
        });
    })?;
    save(&mut test, "desktop-two-servers.png")?;
    test.update_window(window.into(), |root, w, cx| {
        root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
            s.show(Page::Choose, w, cx);
            cx.notify();
        });
    })?;
    save(&mut test, "desktop-two-servers-picker.png")?;

    // Record the Desktop walkthroughs from this isolated sample workspace.
    if let Some(frames) = std::env::var_os("OUTPOST_README_FRAMES") {
        let frame = |name: &str, test: &mut HeadlessAppContext| -> anyhow::Result<()> {
            draw(test)?;
            test.capture_screenshot(window.into())?
                .save(Path::new(&frames).join(format!("{name}.png")))?;
            Ok(())
        };
        for (index, _) in "payments".char_indices() {
            let query = &"payments"[..=index];
            test.update_window(window.into(), |root, _, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.picker
                        .query
                        .update(cx, |input, cx| input.set_value(query, cx));
                });
            })?;
            frame(&format!("picker-{index}"), &mut test)?;
        }
        test.update_window(window.into(), |_, w, cx| {
            w.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
        })?;
        frame("selected", &mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                assert!(s.page == Page::Terminal);
                s.open_find(w, cx);
            });
        })?;
        frame("find", &mut test)?;
        for (index, _) in "ledger".char_indices() {
            let query = &"ledger"[..=index];
            test.update_window(window.into(), |root, _, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.find
                        .query
                        .update(cx, |input, cx| input.set_value(query, cx));
                    s.sync_find(false, cx);
                });
            })?;
            frame(&format!("find-{index}"), &mut test)?;
        }
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                assert!(s.active().unwrap().read(cx).search_status().total >= 2);
                s.step_find(true, cx);
            });
        })?;
        frame("next-match", &mut test)?;

        // Replay a machine image placement and its bytes through the same pane
        // events as a managed terminal, then open it with a real mouse click.
        const IMAGE: &str = "6ead2786fac1435d8934e429701297b4";
        let screenshot = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/images/workspace.png"),
        )?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.close_find(w, cx);
                s.event(
                    json!({"event":"opened","pane":13,"title":"Session table on phones · gpu-02",
                    "server":local,"tool":"kimi","sessionKey":"w-indexer"}),
                    w,
                    cx,
                );
                s.event(
                    json!({"event":"connection","pane":13,"state":{"kind":"connected"}}),
                    w,
                    cx,
                );
                s.active().unwrap().update(cx, |p, cx| {
                    p.reset(120, 34);
                    p.grid_visible = true;
                    p.feed(
                        concat!(
                            "\x1b[?25l\r\n",
                            "  \x1b[1;38;5;141mKimi Code\x1b[0m \x1b[90m· ~/src/web-app\x1b[0m\r\n",
                            "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                            "  \x1b[1;37m> Make the session table fit on a phone. This is how it looks now:\x1b[0m\r\n\r\n  ",
                        )
                        .as_bytes(),
                        cx,
                    );
                });
            });
        })?;
        frame("image-start", &mut test)?;
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.active().unwrap().update(cx, |p, cx| {
                    p.feed(format!("\x1b]7502;{IMAGE};66;21\x07").as_bytes(), cx);
                });
            });
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({"event":"inlineImage","pane":13,"id":IMAGE,"mime":"image/png",
                    "data":STANDARD.encode(&screenshot)}),
                    w,
                    cx,
                );
            });
        })?;
        frame("image-inline", &mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            let pane = root
                .downcast::<Workspace>()
                .unwrap()
                .read(cx)
                .active()
                .unwrap();
            let p = pane.read(cx);
            assert!(p.inline_image_ready(IMAGE));
            let cell = p.cell_for_test();
            let position = p.bounds_for_test().origin + point(cell.width * 15., cell.height * 9.);
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        })?;
        draw(&mut test)?;
        frame("image-viewer", &mut test)?;
        test.update_window(window.into(), |root, _, cx| {
            assert_eq!(
                root.downcast::<Workspace>()
                    .unwrap()
                    .read(cx)
                    .files
                    .preview_id
                    .as_deref(),
                Some(format!("inline-image:{IMAGE}").as_str())
            );
        })?;

        // The README's opening scene: agents on three machines behind two servers.
        // One finishes in view and one in a background tab, then the background tab
        // opens on its result. Pane events and output are what the bridge delivers.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.close_viewer(w, cx);
                for id in s.panes.keys().copied().collect::<Vec<_>>() {
                    s.remove_pane(id);
                }
                s.show(Page::Terminal, w, cx);
                let open = |s: &mut Workspace, n: u64, title: &str, origin: &str, tool: &str, key: &str, detail: &str, w: &mut Window, cx: &mut Context<Workspace>| {
                    s.event(
                        json!({"event": "opened", "pane": n, "title": title, "server": origin, "tool": tool, "sessionKey": key}),
                        w,
                        cx,
                    );
                    s.event(json!({"event": "connection", "pane": n, "state": { "kind": "connected" }}), w, cx);
                    s.event(
                        json!({"event": "activity", "pane": n, "activity": { "state": "working", "detail": detail }}),
                        w,
                        cx,
                    );
                    *s.remote.get(&n).expect("opened pane")
                };
                let payments = open(s, 21, "Payments migration · build-01", local, "claude", "w-payments", "Running the migration tests", w, cx);
                s.split_at = Some((payments, Axis::Across));
                let docs = open(s, 22, "Open-source docs · Home workstation", server, "codex", "h-docs", "Checking links", w, cx);
                let indexer = open(s, 23, "Search indexer · gpu-02", local, "kimi", "w-indexer", "Benchmarking", w, cx);
                for (id, cols, output) in [
                    (
                        payments,
                        64,
                        concat!(
                            "\x1b[?25l\r\n",
                            "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/src/payments\x1b[0m\r\n",
                            "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                            "  \x1b[1;37m> Move ledger writes to the new payments schema\x1b[0m\r\n\r\n",
                            "  \x1b[32m●\x1b[0m \x1b[1mRead\x1b[0m \x1b[36mmigrations/0042_ledger.sql\x1b[0m\r\n",
                            "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/ledger/writer.ts\x1b[0m \x1b[32m+51\x1b[0m \x1b[31m-19\x1b[0m\r\n",
                            "  \x1b[34m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mmake test-migrations\x1b[0m\r\n",
                            "    \x1b[32m✔\x1b[0m ledger rows keep their order \x1b[90m(41ms)\x1b[0m\r\n",
                            "    \x1b[36m⠋\x1b[0m Running against the staging snapshot…"
                        ),
                    ),
                    (
                        docs,
                        64,
                        concat!(
                            "\x1b[?25l\r\n",
                            "  \x1b[1;38;5;75mOpenAI Codex\x1b[0m \x1b[90m· ~/oss/docs\x1b[0m\r\n",
                            "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                            "  \x1b[1;37m> Rewrite the getting started guide\x1b[0m\r\n\r\n",
                            "  \x1b[32m✓\x1b[0m Updated \x1b[36mdocs/getting-started.md\x1b[0m\r\n",
                            "  \x1b[32m✓\x1b[0m Added \x1b[36mdocs/images/first-run.png\x1b[0m\r\n",
                            "  \x1b[36m•\x1b[0m Checking links \x1b[90m(24 of 38)\x1b[0m"
                        ),
                    ),
                    (
                        indexer,
                        120,
                        concat!(
                            "\x1b[?25l\r\n",
                            "  \x1b[1;38;5;141mKimi Code\x1b[0m \x1b[90m· ~/src/search\x1b[0m\r\n",
                            "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                            "  \x1b[1;37m> Find out why reindexing slows down after 10k documents\x1b[0m\r\n\r\n",
                            "  \x1b[32m•\x1b[0m Read \x1b[36msrc/index/batch.rs\x1b[0m\r\n",
                            "  \x1b[32m•\x1b[0m Ran \x1b[90mcargo bench --bench reindex\x1b[0m\r\n",
                            "  \x1b[36m•\x1b[0m Comparing flush strategies…"
                        ),
                    ),
                ] {
                    s.panes[&id].update(cx, |p, cx| {
                        p.reset(cols, 34);
                        p.grid_visible = true;
                        p.feed(output.as_bytes(), cx);
                    });
                }
                s.select(payments, w, cx);
                cx.notify();
            });
        })?;
        frame("agents-start", &mut test)?;
        let feed = |test: &mut HeadlessAppContext, pane: u64, output: &str| -> anyhow::Result<()> {
            test.update_window(window.into(), |root, _, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    let id = s.remote[&pane];
                    s.panes[&id].update(cx, |p, cx| p.feed(output.as_bytes(), cx));
                });
            })
        };
        let activity = |test: &mut HeadlessAppContext,
                        pane: u64,
                        state: &str|
         -> anyhow::Result<()> {
            test.update_window(window.into(), |root, w, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.event(
                        json!({"event": "activity", "pane": pane, "activity": { "state": state }}),
                        w,
                        cx,
                    );
                });
            })
        };
        // Replace the spinner line as a coding tool redraws its status.
        let redraw = "\r\x1b[2K";
        feed(
            &mut test,
            21,
            &format!("{redraw}    \x1b[32m✔\x1b[0m refunds point at their original entry \x1b[90m(37ms)\x1b[0m\r\n    \x1b[36m⠙\x1b[0m Running against the staging snapshot…"),
        )?;
        feed(
            &mut test,
            22,
            &format!("{redraw}  \x1b[36m•\x1b[0m Checking links \x1b[90m(31 of 38)\x1b[0m"),
        )?;
        frame("agents-step-0", &mut test)?;
        feed(
            &mut test,
            21,
            &format!("{redraw}    \x1b[32m✔\x1b[0m backfill can run twice safely \x1b[90m(112ms)\x1b[0m\r\n    \x1b[36m⠹\x1b[0m Running against the staging snapshot…"),
        )?;
        frame("agents-step-1", &mut test)?;
        feed(
            &mut test,
            21,
            concat!(
                "\r\x1b[2K    \x1b[32m✔\x1b[0m staging snapshot migrates cleanly \x1b[90m(2.4s)\x1b[0m\r\n\r\n",
                "  \x1b[32m●\x1b[0m Ledger writes now go to \x1b[36mpayments.ledger_entries\x1b[0m.\r\n",
                "    All 14 migration tests pass. Ready for your review.\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 21, "finished")?;
        frame("agents-payments-done", &mut test)?;
        feed(
            &mut test,
            23,
            concat!(
                "\r\x1b[2K  \x1b[32m•\x1b[0m Compared flush strategies\r\n\r\n",
                "  The batch writer flushes its whole buffer on every commit, so each commit\r\n",
                "  costs more as the buffer grows. Flushing only the new segments brings a\r\n",
                "  10k-document reindex from \x1b[1m48s\x1b[0m down to \x1b[1m6s\x1b[0m.\r\n\r\n",
                "  Shall I open a pull request with the change?\r\n\r\n",
                "  \x1b[38;5;141m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 23, "finished")?;
        frame("agents-indexer-done", &mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                let id = s.remote[&23];
                s.select(id, w, cx);
            });
        })?;
        frame("agents-indexer", &mut test)?;
    }

    Ok(())
}

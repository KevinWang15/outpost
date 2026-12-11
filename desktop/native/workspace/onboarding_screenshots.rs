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
                notifications: NotificationLevel::Off,
                profiles: vec![shell_profile],
                ..Default::default()
            }),
            accounts: Value::Null,
            error: String::new(),
        });
    });

    let (bridge, commands) = Bridge::recording();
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
    let recent = |id: &str, name: &str, machine: &str, origin: &str, tool: &str, minutes: f64, pending: u32| {
        let ts = now - minutes * 60_000.;
        json!({
            "id": id,
            "title": format!("{name} · {machine}"),
            "machine": machine,
            "server": origin,
            "tool": tool,
            "lastConnectedAt": ts,
            "lastActivityAt": ts,
            "pendingPrompts": pending,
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
                    recent("w-payments", "Payments migration", "build-01", local, "claude", 3., 2),
                    recent("h-docs", "Open-source docs", "Home workstation", server, "codex", 21., 0),
                    recent("w-indexer", "Search indexer", "gpu-02", local, "kimi", 130., 1),
                    recent("h-router", "Router cleanup", "Home workstation", server, "antigravity", 1500., 0)
                ],
                "sessions": [
                    json!({
                        "id": "w-payments",
                        "title": "Payments migration · build-01",
                        "server": local,
                        "detail": "claude · ~/src/payments · running",
                        "tool": "claude",
                        "pendingPrompts": 2,
                    }),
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
            if let Some(p) = s.panes.get(&work) {
                p.update(cx, |p, _| p.pending_prompts = 2);
            }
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
                s.service_event(
                    crate::service::ServiceEvent::InlineImage {
                        pane: 13,
                        id: IMAGE.into(),
                        mime: "image/png".into(),
                        data: bytes::Bytes::copy_from_slice(&screenshot),
                    },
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
        let activity =
            |test: &mut HeadlessAppContext, pane: u64, state: &str| -> anyhow::Result<()> {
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
            &format!(
                "{redraw}    \x1b[32m✔\x1b[0m refunds point at their original entry \x1b[90m(37ms)\x1b[0m\r\n    \x1b[36m⠙\x1b[0m Running against the staging snapshot…"
            ),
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
            &format!(
                "{redraw}    \x1b[32m✔\x1b[0m backfill can run twice safely \x1b[90m(112ms)\x1b[0m\r\n    \x1b[36m⠹\x1b[0m Running against the staging snapshot…"
            ),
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

        // One full-width session at a time, as the bridge opens it.
        let solo = |test: &mut HeadlessAppContext,
                    pane: u64,
                    title: &str,
                    output: &str|
         -> anyhow::Result<()> {
            test.update_window(window.into(), |root, w, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    for id in s.panes.keys().copied().collect::<Vec<_>>() {
                        s.remove_pane(id);
                    }
                    s.show(Page::Terminal, w, cx);
                    s.event(
                        json!({"event": "opened", "pane": pane, "title": title, "server": local, "tool": "claude", "sessionKey": "w-payments"}),
                        w,
                        cx,
                    );
                    s.event(json!({"event": "connection", "pane": pane, "state": { "kind": "connected" }}), w, cx);
                    s.event(
                        json!({"event": "activity", "pane": pane, "activity": { "state": "working" }}),
                        w,
                        cx,
                    );
                    s.active().unwrap().update(cx, |p, cx| {
                        p.reset(120, 34);
                        p.grid_visible = true;
                        p.feed(output.as_bytes(), cx);
                    });
                    cx.notify();
                });
            })
        };

        // An agent finds how a past conversation on another machine, in another
        // coding tool, solved the same problem. The tool calls are Outpost's MCP.
        solo(
            &mut test,
            31,
            "Flaky ledger test · build-01",
            concat!(
                "\x1b[?25l\r\n",
                "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/src/payments\x1b[0m\r\n",
                "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                "  \x1b[1;37m> The ledger ordering test is flaky again. We fixed this once on another machine.\x1b[0m\r\n",
                "  \x1b[1;37m  Find out how, and do the same here.\x1b[0m\r\n\r\n",
                "  \x1b[36m⠋\x1b[0m Searching past conversations…"
            ),
        )?;
        frame("history-ask", &mut test)?;
        feed(
            &mut test,
            31,
            concat!(
                "\r\x1b[2K  \x1b[32m●\x1b[0m \x1b[1moutpost - search_history\x1b[0m \x1b[90m(MCP)\x1b[0m(query: \"how did we fix the flaky ledger ordering test\", mode: \"semantic\")\r\n",
                "    \x1b[90m⎿\x1b[0m  {\"results\":[{\"machine\":{\"name\":\"gpu-02\"},\"tool\":\"codex\",\"title\":\"Stabilize the ledger tests\",\r\n",
                "       \"timestamp\":\"2026-11-14T16:02:11+08:00\",\"text\":\"Rows written in the same millisecond come back in…\r\n",
                "       \x1b[90m… +41 lines (ctrl+o to expand)\x1b[0m\r\n\r\n",
                "  \x1b[36m⠙\x1b[0m Reading the conversation…"
            ),
        )?;
        frame("history-search", &mut test)?;
        feed(
            &mut test,
            31,
            concat!(
                "\r\x1b[2K  \x1b[32m●\x1b[0m \x1b[1moutpost - read_context\x1b[0m \x1b[90m(MCP)\x1b[0m(cursor: \"271901.atrPmlTEMAF8Y\")\r\n",
                "    \x1b[90m⎿\x1b[0m  {\"machine\":{\"name\":\"gpu-02\"},\"tool\":\"codex\",\"messages\":[{\"role\":\"user\",\"text\":\"The ledger…\r\n",
                "       \x1b[90m… +87 lines (ctrl+o to expand)\x1b[0m\r\n\r\n",
                "  \x1b[36m⠹\x1b[0m Thinking…"
            ),
        )?;
        frame("history-context", &mut test)?;
        feed(
            &mut test,
            31,
            concat!(
                "\r\x1b[2K  \x1b[37m●\x1b[0m On Nov 14 a Codex session on \x1b[1mgpu-02\x1b[0m found the cause: rows written in the same\r\n",
                "    millisecond came back in any order. It sorted by \x1b[36m(created_at, id)\x1b[0m and froze the clock\r\n",
                "    in the test. I made the same change here.\r\n\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/ledger/query.ts\x1b[0m \x1b[32m+3\x1b[0m \x1b[31m-1\x1b[0m\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mmake test-ledger RUNS=50\x1b[0m\r\n",
                "    \x1b[32m✔\x1b[0m ledger rows keep their order \x1b[90m(50 of 50 runs)\x1b[0m\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 31, "finished")?;
        frame("history-answer", &mut test)?;

        // An agent sends screenshots and a proposal from its machine. Its session
        // files arrive as the session service lists them, with their bytes.
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/images");
        let shots = [
            (
                "1d8e6b0c4f2a4e7bb1f0c9d2a3e4f5a6",
                "machines-phone.png",
                std::fs::read(docs.join("phone.png"))?,
            ),
            (
                "7c1f2e3d4b5a49688f7e6d5c4b3a2918",
                "machines-desktop.png",
                std::fs::read(docs.join("workspace.png"))?,
            ),
        ];
        const PROPOSAL_ID: &str = "e2b4c6d8f0a1430597b8c9dae0f1a2b3";
        const PROPOSAL: &str = concat!(
            "# Machines page on phones\n\n",
            "## Problem\n\n",
            "The session table needs 900 px. On a phone it scrolls sideways and hides **Connect**.\n\n",
            "## Proposal\n\n",
            "- Show each session as a card with its name, coding tool and status.\n",
            "- Keep **Connect** on the card, within reach of a thumb.\n",
            "- Move **Software** and **Proxies** below the sessions.\n\n",
            "## Checked\n\n",
            "- Phone widths from 360 px to 430 px\n",
            "- No change above 760 px\n",
        );
        solo(
            &mut test,
            32,
            "Machines page on phones · build-01",
            concat!(
                "\x1b[?25l\r\n",
                "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/src/web-app\x1b[0m\r\n",
                "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                "  \x1b[1;37m> Make the Machines page work on phones. Send me screenshots and a short\x1b[0m\r\n",
                "  \x1b[1;37m  proposal before you commit.\x1b[0m\r\n\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36mfrontend/workspace/Sessions.tsx\x1b[0m \x1b[32m+86\x1b[0m \x1b[31m-41\x1b[0m\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mnpm run screenshots -- machines\x1b[0m\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mWrite\x1b[0m \x1b[36mPROPOSAL.md\x1b[0m\r\n",
                "  \x1b[36m⠋\x1b[0m Sending files…"
            ),
        )?;
        frame("files-start", &mut test)?;
        feed(
            &mut test,
            32,
            concat!(
                "\r\x1b[2K  \x1b[32m●\x1b[0m \x1b[1moutpost - publish_file\x1b[0m \x1b[90m(MCP)\x1b[0m(path: \"/home/dev/src/web-app/shots/machines-phone.png\")\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1moutpost - publish_file\x1b[0m \x1b[90m(MCP)\x1b[0m(path: \"/home/dev/src/web-app/shots/machines-desktop.png\")\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1moutpost - publish_file\x1b[0m \x1b[90m(MCP)\x1b[0m(path: \"/home/dev/src/web-app/PROPOSAL.md\")\r\n\r\n",
                "  \x1b[37m●\x1b[0m I sent two screenshots and PROPOSAL.md to your session files. I'll commit\r\n",
                "    once you're happy with them.\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
            ),
        )?;
        let listed: Vec<Value> = shots
            .iter()
            .map(|(id, name, bytes)| {
                json!({"id": id, "name": name, "size": bytes.len(), "createdAt": "2026-12-07T09:41:00.000Z",
                    "mediaType": "image/png", "source": "published"})
            })
            .chain([json!({"id": PROPOSAL_ID, "name": "PROPOSAL.md", "size": PROPOSAL.len(),
                "createdAt": "2026-12-07T09:41:00.000Z", "mediaType": "text/markdown", "source": "published"})])
            .collect();
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({"event": "files", "pane": 32, "files": listed}),
                    w,
                    cx,
                );
            });
        })?;
        activity(&mut test, 32, "finished")?;
        frame("files-sent", &mut test)?;
        // Open the panel. It asks for each image's thumbnail in turn.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                let id = s.remote[&32];
                s.open_files(id, w, cx);
            });
        })?;
        let preview = |test: &mut HeadlessAppContext,
                       id: &str,
                       bytes: &[u8]|
         -> anyhow::Result<()> {
            draw(test)?;
            test.update_window(window.into(), |root, w, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    s.service_event(
                        crate::service::ServiceEvent::Preview {
                            pane: 32,
                            id: id.into(),
                            kind: crate::service::panes::PreviewKind::Image,
                            mime: "image/png".into(),
                            data: bytes::Bytes::copy_from_slice(bytes),
                        },
                        w,
                        cx,
                    );
                });
            })?;
            draw(test)
        };
        for (id, _, bytes) in &shots {
            preview(&mut test, id, bytes)?;
        }
        // The panel fades in on the app's clock; show it once it has.
        test.advance_clock(std::time::Duration::from_millis(400));
        draw(&mut test)?;
        frame("files-panel", &mut test)?;
        test.update_window(window.into(), |root, _, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                let id = s.remote[&32];
                let file = items(&s.panes[&id].read(cx).files)[0].clone();
                s.view_file(id, &file, cx);
            });
        })?;
        preview(&mut test, shots[0].0, &shots[0].2)?;
        frame("files-image", &mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                let id = s.remote[&32];
                let file = items(&s.panes[&id].read(cx).files)[2].clone();
                s.close_viewer(w, cx);
                s.view_file(id, &file, cx);
            });
        })?;
        draw(&mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.service_event(
                    crate::service::ServiceEvent::Preview {
                        pane: 32,
                        id: PROPOSAL_ID.into(),
                        kind: crate::service::panes::PreviewKind::Markdown,
                        mime: "application/octet-stream".into(),
                        data: bytes::Bytes::from_static(PROPOSAL.as_bytes()),
                    },
                    w,
                    cx,
                );
            });
        })?;
        draw(&mut test)?;
        frame("files-proposal", &mut test)?;

        // Files dropped on a session upload to its machine, and the agent gets
        // their paths there. The drop goes through the window's own file drop
        // events; the session service's progress and paste are replayed.
        let drops =
            std::env::temp_dir().join(format!("outpost-readme-drop-{}", std::process::id()));
        std::fs::create_dir_all(&drops)?;
        let dropped = [
            ("ci-run-4812.log", 1_884_160),
            ("checkout-trace.zip", 3_565_158),
        ]
        .map(|(name, size)| {
            let path = drops.join(name);
            std::fs::write(&path, vec![0u8; size]).map(|_| (path, size as u64))
        });
        let dropped = dropped.into_iter().collect::<std::io::Result<Vec<_>>>()?;
        solo(
            &mut test,
            33,
            "Checkout test on CI · build-01",
            concat!(
                "\x1b[?25l\r\n",
                "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/src/shop\x1b[0m\r\n",
                "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m The checkout test fails on CI but passes for me. Here's the log and the trace: \x1b[?25h"
            ),
        )?;
        activity(&mut test, 33, "idle")?;
        frame("upload-start", &mut test)?;
        let position = test.update_window(window.into(), |root, _, cx| {
            let s = root.downcast::<Workspace>().unwrap().read(cx);
            let bounds = s.watches[&s.remote[&33]].1.bounds().unwrap();
            point(
                bounds.left() + bounds.size.width * 0.32,
                bounds.top() + px(150.),
            )
        })?;
        let paths: Vec<std::path::PathBuf> = dropped.iter().map(|(path, _)| path.clone()).collect();
        for event in [
            gpui::FileDropEvent::Entered {
                position,
                paths: gpui::ExternalPaths(paths.into()),
            },
            gpui::FileDropEvent::Pending { position },
            gpui::FileDropEvent::Submit { position },
        ] {
            test.update_window(window.into(), |_, w, cx| {
                w.dispatch_event(PlatformInput::FileDrop(event), cx);
            })?;
            draw(&mut test)?;
        }
        test.advance_clock(std::time::Duration::from_millis(400));
        frame("upload-menu", &mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                assert!(matches!(s.overlay, Some(OverlayMenu::Dropped(..))));
                let id = s.remote[&33];
                s.upload_dropped(id, w, cx);
            });
        })?;
        let total: u64 = dropped.iter().map(|(_, size)| size).sum();
        let progress = |test: &mut HeadlessAppContext,
                        index: usize,
                        sent: u64|
         -> anyhow::Result<()> {
            test.update_window(window.into(), |root, w, cx| {
                root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                    let name = dropped[index].0.file_name().unwrap().to_string_lossy();
                    s.event(
                        json!({"event": "upload", "pane": 33, "name": name, "index": index, "count": dropped.len(),
                            "sent": sent, "total": total}),
                        w,
                        cx,
                    );
                });
            })
        };
        for (step, (index, sent)) in [(0, 620_000), (0, 1_884_160), (1, 3_400_000), (1, 5_449_318)]
            .into_iter()
            .enumerate()
        {
            progress(&mut test, index, sent)?;
            frame(&format!("upload-progress-{step}"), &mut test)?;
        }
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(json!({"event": "upload", "pane": 33, "done": true}), w, cx);
            });
        })?;
        // The session service pastes the paths on the machine into the prompt.
        let stored = "/home/dev/.outpost/files/5f0c2a7e-91d4-4b8a-a3e6-0d4c7b2e9f15";
        feed(
            &mut test,
            33,
            &format!(
                "{stored}/9b2e4d6f8a0c4e1b8d3f5a7c9e1b3d5f/content/ci-run-4812.log {stored}/3c5e7a9b1d2f4e6a8c0b2d4f6a8c0e2b/content/checkout-trace.zip "
            ),
        )?;
        frame("upload-pasted", &mut test)?;
        activity(&mut test, 33, "working")?;
        feed(
            &mut test,
            33,
            concat!(
                "\r\n\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mRead\x1b[0m \x1b[36mci-run-4812.log\x1b[0m \x1b[90m(18,214 lines)\x1b[0m\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mnpx playwright show-trace --stdout checkout-trace.zip\x1b[0m\r\n\r\n",
                "  \x1b[37m●\x1b[0m On CI the test clicks \x1b[1mPay\x1b[0m before the payment stub has started: the trace shows\r\n",
                "    the request to \x1b[36m/stub/payments\x1b[0m failing after 50 ms, and line 9,402 of the log shows\r\n",
                "    the stub ready 1.2 s later. Locally the stub is already running. I'll make the test wait\r\n",
                "    for the stub's health check.\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 33, "finished")?;
        frame("upload-answer", &mut test)?;
        std::fs::remove_dir_all(&drops).ok();

        // A screenshot pasted into Claude Code, which shows it in the prompt as a
        // numbered placeholder. The promo video uses these frames; no GIF does.
        solo(
            &mut test,
            34,
            "Checkout on phones · build-01",
            concat!(
                "\x1b[?25l\r\n",
                "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/src/shop\x1b[0m\r\n",
                "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m On phones, the Pay button covers the order total. Here's how it looks: \x1b[?25h"
            ),
        )?;
        activity(&mut test, 34, "idle")?;
        frame("paste-start", &mut test)?;
        feed(&mut test, 34, "[Image #1] ")?;
        frame("paste-image", &mut test)?;
        activity(&mut test, 34, "working")?;
        feed(
            &mut test,
            34,
            concat!(
                "\r\n\r\n",
                "  \x1b[37m●\x1b[0m I can see it: below 400 px the sticky \x1b[1mPay\x1b[0m bar sits on top of the order total.\r\n",
                "    I'll give the total its own row above the bar on small screens.\r\n\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/checkout/PayBar.tsx\x1b[0m \x1b[32m+9\x1b[0m \x1b[31m-3\x1b[0m\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mnpm run screenshots -- checkout\x1b[0m\r\n\r\n",
                "  \x1b[37m●\x1b[0m The total now shows above the Pay bar at every width from 320 px up.\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 34, "finished")?;
        frame("paste-answer", &mut test)?;

        // Session TODO: scratchpad + queued pending prompts tied to the session,
        // subtle pending-prompt indicator on the tab, and one-click Type In.
        let todo_pane_id = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                for id in s.panes.keys().copied().collect::<Vec<_>>() {
                    s.remove_pane(id);
                }
                s.show(Page::Terminal, w, cx);
                s.event(
                    json!({"event": "opened", "pane": 35, "title": "Payments migration · build-01", "server": local, "tool": "claude", "sessionKey": "w-payments"}),
                    w,
                    cx,
                );
                s.event(json!({"event": "connection", "pane": 35, "state": { "kind": "connected" }}), w, cx);
                s.event(json!({"event": "activity", "pane": 35, "activity": { "state": "idle" }}), w, cx);
                s.event(
                    json!({"event": "opened", "pane": 36, "title": "Search indexer · gpu-02", "server": local, "tool": "kimi", "sessionKey": "w-indexer"}),
                    w,
                    cx,
                );
                s.event(json!({"event": "connection", "pane": 36, "state": { "kind": "connected" }}), w, cx);
                let p35 = s.remote[&35];
                let p36 = s.remote[&36];
                s.panes[&p35].update(cx, |p, cx| {
                    p.pending_prompts = 2;
                    p.reset(120, 34);
                    p.grid_visible = true;
                    p.feed(
                        concat!(
                            "\x1b[?25l\r\n",
                            "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/src/payments\x1b[0m\r\n",
                            "  \x1b[90m──────────────────────────────────────────────────\x1b[0m\r\n\r\n",
                            "  \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/ledger/writer.ts\x1b[0m \x1b[32m+51\x1b[0m \x1b[31m-19\x1b[0m\r\n",
                            "  \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mmake test-migrations\x1b[0m\r\n",
                            "    \x1b[32m✔\x1b[0m All 14 migration tests passed \x1b[90m(2.4s)\x1b[0m\r\n\r\n",
                            "  \x1b[37m●\x1b[0m Ledger writes now go to \x1b[36mpayments.ledger_entries\x1b[0m. Ready for the next step.\r\n\r\n",
                            "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
                        )
                        .as_bytes(),
                        cx,
                    );
                });
                s.panes[&p36].update(cx, |p, _| p.pending_prompts = 1);
                s.select(p35, w, cx);
                cx.notify();
                p35
            })
        })?;
        frame("todo-start", &mut test)?;
        while commands.try_recv().is_ok() {}
        let todo_load_seq = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.open_session_todo(todo_pane_id, w, cx);
                s.todo.load_seq
            })
        })?;
        let prompt1_uid = test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "sessionTodo",
                        "pane": 35,
                        "seq": todo_load_seq,
                        "scratchpad": "Staging DB migrated cleanly.\n- Verify webhook retry idempotency before cutover\n- Confirm ledger metrics panel reads payments.ledger_entries",
                        "prompts": [
                            {
                                "id": "p-1",
                                "text": "Run the webhook retry test suite and summarize any flaky cases"
                            },
                            {
                                "id": "p-2",
                                "text": "Draft the staging -> production rollout checklist with rollback SQL"
                            }
                        ],
                        "updatedAt": "2026-12-11T03:50:00Z"
                    }),
                    w,
                    cx,
                );
                s.todo.saved_once = true;
                s.todo.prompts[0].uid
            })
        })?;
        frame("todo-drawer", &mut test)?;
        while commands.try_recv().is_ok() {}
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.add_todo_prompt(w, cx);
                if let Some(last) = s.todo.prompts.last() {
                    last.input.update(cx, |tb, cx| {
                        tb.set_value(
                            "Check that Grafana dashboards query payments.ledger_entries",
                            cx,
                        );
                    });
                }
            });
        })?;
        test.run_until_parked();
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.flush_session_todo(cx);
                while let Some(seq) = s.todo.in_flight.get(&todo_pane_id).copied() {
                    s.event(
                        json!({"event": "sessionTodoSaved", "pane": 35, "seq": seq}),
                        w,
                        cx,
                    );
                }
            });
        })?;
        frame("todo-added", &mut test)?;
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.type_in_todo_prompt(prompt1_uid, w, cx);
            });
        })?;
        feed(
            &mut test,
            35,
            "Run the webhook retry test suite and summarize any flaky cases",
        )?;
        frame("todo-typed", &mut test)?;
        activity(&mut test, 35, "working")?;
        feed(
            &mut test,
            35,
            concat!(
                "\r\n\r\n",
                "  \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mmake test-webhooks RUNS=10\x1b[0m\r\n",
                "    \x1b[32m✔\x1b[0m duplicate callback honors idempotency key \x1b[90m(10/10)\x1b[0m\r\n",
                "    \x1b[32m✔\x1b[0m 429 retry respects Retry-After backoff \x1b[90m(10/10)\x1b[0m\r\n\r\n",
                "  \x1b[37m●\x1b[0m All 12 webhook retry tests passed across 10 consecutive runs with zero flakes.\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 35, "finished")?;
        // Let the transient "Typed prompt into terminal" toast fade before the final frame.
        test.advance_clock(std::time::Duration::from_secs(4));
        frame("todo-answer", &mut test)?;

        // Direct agent-to-agent delegation across two machines in a split tab:
        // Claude Code on build-01 calls `message_session`, Kimi Code on gpu-02
        // receives it automatically, runs the benchmark, and its final reply
        // arrives back in the left pane.
        test.update_window(window.into(), |root, w, cx| {
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                for id in s.panes.keys().copied().collect::<Vec<_>>() {
                    s.remove_pane(id);
                }
                s.show(Page::Terminal, w, cx);
                let open = |s: &mut Workspace, n: u64, title: &str, tool: &str, key: &str, w: &mut Window, cx: &mut Context<Workspace>| {
                    s.event(
                        json!({"event": "opened", "pane": n, "title": title, "server": local, "tool": tool, "sessionKey": key}),
                        w,
                        cx,
                    );
                    s.event(json!({"event": "connection", "pane": n, "state": { "kind": "connected" }}), w, cx);
                    s.remote[&n]
                };
                let left = open(s, 37, "Release manager · build-01", "claude", "w-release", w, cx);
                s.split_at = Some((left, Axis::Across));
                let right = open(s, 38, "Benchmark runner · gpu-02", "kimi", "w-indexer", w, cx);
                s.event(json!({"event": "activity", "pane": 37, "activity": { "state": "working" }}), w, cx);
                s.event(json!({"event": "activity", "pane": 38, "activity": { "state": "idle" }}), w, cx);
                for (id, output) in [
                    (
                        left,
                        concat!(
                            "\x1b[?25l\r\n",
                            "  \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90mv2.1 · ~/src/payments\x1b[0m\r\n",
                            "  \x1b[90m──────────────────────────────────────────────\x1b[0m\r\n\r\n",
                            "  \x1b[1;37m> Ask @benchmark-runner to run the 10k reindex\x1b[0m\r\n",
                            "  \x1b[1;37m  benchmark on main before we tag v1.1.0.\x1b[0m\r\n\r\n",
                            "  \x1b[36m⠋\x1b[0m Delegating to @benchmark-runner…"
                        ),
                    ),
                    (
                        right,
                        concat!(
                            "\x1b[?25l\r\n",
                            "  \x1b[1;38;5;141mKimi Code\x1b[0m \x1b[90m· ~/src/search\x1b[0m\r\n",
                            "  \x1b[90m──────────────────────────────────────────────\x1b[0m\r\n\r\n",
                            "  \x1b[90mReady on gpu-02 · branch main (clean)\x1b[0m\r\n\r\n",
                            "  \x1b[38;5;141m>\x1b[0m \x1b[?25h"
                        ),
                    ),
                ] {
                    s.panes[&id].update(cx, |p, cx| {
                        p.reset(64, 34);
                        p.grid_visible = true;
                        p.feed(output.as_bytes(), cx);
                    });
                }
                s.select(left, w, cx);
                cx.notify();
            });
        })?;
        frame("delegate-ask", &mut test)?;
        feed(
            &mut test,
            37,
            concat!(
                "\r\x1b[2K  \x1b[32m●\x1b[0m \x1b[1moutpost - message_session\x1b[0m \x1b[90m(MCP)\x1b[0m\r\n",
                "    \x1b[90m⎿\x1b[0m  to: \"Benchmark runner\" (gpu-02) · delivered\r\n\r\n",
                "  \x1b[37m●\x1b[0m Sent the benchmark request to \x1b[1m@benchmark-runner\x1b[0m.\r\n",
                "    Its reply will arrive here automatically.\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 37, "idle")?;
        feed(
            &mut test,
            38,
            concat!(
                "\x1b[?25l\x1b[33m[Outpost: From @release-manager]\x1b[0m\r\n",
                "    Run the 10k reindex benchmark on main and report\r\n",
                "    total time, p50/p99 latency, and peak RSS.\r\n\r\n",
                "  \x1b[32m•\x1b[0m Ran \x1b[90mgit pull --ff-only\x1b[0m\r\n",
                "  \x1b[36m⠋\x1b[0m Running \x1b[90mcargo bench --bench reindex -- 10000\x1b[0m…"
            ),
        )?;
        activity(&mut test, 38, "working")?;
        frame("delegate-sent", &mut test)?;
        feed(
            &mut test,
            38,
            concat!(
                "\r\x1b[2K  \x1b[32m•\x1b[0m Warmup complete \x1b[90m(1.2s)\x1b[0m\r\n",
                "  \x1b[36m⠙\x1b[0m Measuring 10,000 docs \x1b[90m(7,400 / 10,000)\x1b[0m…"
            ),
        )?;
        frame("delegate-working", &mut test)?;
        feed(
            &mut test,
            38,
            concat!(
                "\r\x1b[2K  \x1b[32m•\x1b[0m Benchmark finished \x1b[90m(5.8s)\x1b[0m\r\n\r\n",
                "  \x1b[32m●\x1b[0m 10k reindex on \x1b[36mmain\x1b[0m completed in \x1b[1m5.8s\x1b[0m\r\n",
                "    (p50 \x1b[1m0.41ms\x1b[0m, p99 \x1b[1m1.9ms\x1b[0m, peak RSS \x1b[1m184 MiB\x1b[0m).\r\n",
                "    No regressions vs v1.0.5.\r\n\r\n",
                "  \x1b[38;5;141m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 38, "finished")?;
        feed(
            &mut test,
            37,
            concat!(
                "\x1b[?25l\x1b[33m[Outpost: Reply from @benchmark-runner]\x1b[0m\r\n",
                "    10k reindex on main completed in 5.8s\r\n",
                "    (p50 0.41ms, p99 1.9ms, peak RSS 184 MiB).\r\n",
                "    No regressions vs v1.0.5.\r\n\r\n",
                "  \x1b[36m⠹\x1b[0m Reviewing release checklist…"
            ),
        )?;
        activity(&mut test, 37, "working")?;
        frame("delegate-replied", &mut test)?;
        feed(
            &mut test,
            37,
            concat!(
                "\r\x1b[2K  \x1b[37m●\x1b[0m Benchmark from \x1b[1m@benchmark-runner\x1b[0m on \x1b[1mgpu-02\x1b[0m is\r\n",
                "    green (\x1b[1m5.8s\x1b[0m, p99 \x1b[1m1.9ms\x1b[0m, \x1b[1m184 MiB\x1b[0m RSS).\r\n",
                "    All release gates pass — ready to tag \x1b[36mv1.1.0\x1b[0m.\r\n\r\n",
                "  \x1b[38;5;209m>\x1b[0m \x1b[?25h"
            ),
        )?;
        activity(&mut test, 37, "finished")?;
        frame("delegate-done", &mut test)?;
    }

    Ok(())
}

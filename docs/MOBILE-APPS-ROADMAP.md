# Mobile apps roadmap for Android and iOS

**Development roadmap · 14 December 2026**

Open a session on your phone while an agent is working, read its output, answer a question in Chinese, and return to your laptop with the terminal layout intact. The agent keeps running even if the phone loses its connection or the OS closes the app.

The native apps connect to **remote sessions through an existing Outpost server**. The [machine owns the agent and its terminal](V3.md), and the server authorizes access. The phone needs a reachable server address. A desktop server listening only on `127.0.0.1` is local to that computer. All releases keep shells, agents and the server off the phone.

## What works today

The [iOS and Android apps](../mobile/README.md) use one Rust phone UI. Both share the terminal renderer and remote client with Desktop. They support browser sign-in, account switching, session search, live checkpoint restore, reconnect, drafts, explicit terminal keys, touch selection, copy and paste. The [remote workspace](../mobile/README.md#remote-workspace) includes session creation, editing and forking, machine profiles, status checks, shared TODOs, image paste, file transfers and terminal preferences. [Foreground alerts](../mobile/README.md#agent-activity) show live agent status, a **Needs you** filter and tappable banners for other sessions. Preview mode replays compact and 180-column examples offline. See the [build and test guide](../mobile/README.md#verify).

The iPhone 18 Pro simulator (iOS 27.2) and ARM64 Android emulator (API 37) both displayed a live machine-owned terminal with a synthetic coding tool. The Android check used a temporary loopback-only test browser for approval. Sign-in, cold-launch restoration and local sign-out were checked on both. Automated tests cover interrupted checkpoints, uncertain delivery, marked text and geometry. Real-device Pinyin, lock and unlock, sustained throughput and network changes still need validation.

A phone takes sizing control when focused. It uses the shared native pane client to report the visible terminal dimensions and lets the running program redraw. Zoom and scroll stay local. Reconnecting never restarts a stopped process. Starting, forking or restarting a session is an explicit action. If the server rejects terminal protocol 2, the app names the server that needs updating.

## What the clients share

| Layer | Responsibility |
| --- | --- |
| Terminal and protocol | Reuse the Rust grid, escape sequence handling, scrollback, image placement and [checkpoint restore](../crates/outpost-vt/src/checkpoint.rs). Keep the remote machine responsible for answering terminal queries. |
| Client | [outpost-client](../crates/outpost-client/src) provides authorization, account API calls, session lifecycle, TODOs, profiles, health, typed events, reconnect policy, flow control and rendering acknowledgements. Shell discovery and local server startup remain on Desktop. |
| Rendering | Share [draw planning](../crates/outpost-terminal-view/src/lib.rs) and terminal behavior. Use the same grid for display, selection and search. Keep terminal bytes and per-cell work in Rust. |
| Interface | Start with a session list and one full-screen pane. Design navigation, gestures and keyboard controls for phones. Each OS supplies text input, secure credential storage, file pickers, notifications and lifecycle events. |

## Milestones

Estimates are cumulative for one experienced engineer with access to both device families, a Mac with Xcode and the Android SDK and NDK. Revisit them after the first two milestones.

### 1. Prove the renderer on both phones · 3–7 days

The [pinned GPUI fork](../Cargo.toml) supplies iOS. Android uses [gpui-mobile](https://github.com/itsbalamurali/gpui-mobile/blob/391d8b5bf9803020cf6eba09c5d0758d21fd17f5/Cargo.toml) with [two package re-exports](../mobile/android/compat) so both link to the same GPUI revision. Both development apps build and run. The next checks need physical devices.

Replay one recorded terminal stream on an Android phone and an iPhone. Compare both screens with Desktop for cursor position, Chinese character widths, emoji, box drawing and inline images. Open the keyboard, rotate the device and resume after locking it.

**Continue with GPUI** if both phones render correctly, accept composed text and redraw after resume. If either backend fails these checks or requires a second long-lived GPUI fork, prototype Swift and Kotlin views over the same Rust core using [UniFFI](https://mozilla.github.io/uniffi-rs/latest/). Pass input and batched screen updates across that boundary.

### 2. Attach to a live session · 1–2 weeks

Use a test account on a reachable server. Open a running session, restore its checkpoint, consume live output and send a prompt. Acknowledge output after the viewer applies it. Disconnect during a restore and again during a send.

**Verify that the phone returns to the same running agent** with the correct screen and no duplicated input. If delivery is uncertain, show that state and let the user decide whether to retry.

### 3. Make the terminal usable every day · 3–5 weeks

Use the [mobile web tests](../tests/browser/mobile) as behavioral references. Exercise these cases on physical devices.

- **Compose `你好` with Pinyin.** Keep intermediate keystrokes local. Selecting a candidate must keep the draft open. Send a multiline prompt containing Chinese and emoji exactly once. Test hardware keyboards, Ctrl, Alt, Esc, Tab and arrow keys.
- **Scroll, select, copy and paste by touch.** Verify that a swipe in scrollback sends no input and that a terminal application requesting mouse events receives the intended gestures.
- **Open a wide desktop session on a narrow phone.** Check that the program redraws at the phone’s size. Rotate, show the keyboard and verify the settled grid after each change. Return [terminal control](../crates/outpost-machine/src/terminal/layout.rs) to Desktop and verify the original dimensions.
- **Switch between Wi-Fi and cellular, lock the phone and terminate the app.** Reattach after the agent has produced more output. Verify that another viewer remains usable throughout.

### 4. Ship a private beta · 6–10 weeks

Verify account switching, image paste and published file downloads on physical devices. Add [Chat and pending approvals](CHAT.md) and history search. Extend [Agent needs you notifications](MOBILE-NOTIFICATIONS.md) to background delivery, with separate opt-in for completed turns. Tapping an alert should open the correct account and session. Refresh status on resume even when notifications are disabled.

**Pilot the optional push relay.** Use one credential per deployment and opt in per phone and login. Start with APNs on iPhone and FCM on Android with Google services. For [mainland China](MOBILE-NOTIFICATIONS.md#mainland-china-pilot), confirm manufacturer eligibility before integrating JPush. Keep the plain APK available. Verify lock-screen delivery on real devices with the app process absent before advertising background alerts.

**Test a complete handoff.** Start work on Desktop, approve a request from a phone, save a published file and find the conversation again after restarting the app. Verify that signing out or revoking access prevents an old notification from reopening the session.

### 5. Prepare for release · 2–4 months

Run signed builds on both platforms. Test accessibility, memory use during long scrollback and large transfers, battery use while idle, sustained output and recovery after OS termination. Compare the same workloads on a lower-end Android phone and an iPhone. Record the device models, OS versions and results before setting release thresholds.

The manual mobile CI suite builds both targets. Keep shared client and Desktop regression tests green. Require a real-device pass on both platforms before publishing. The existing `npm run test:mobile` suite covers the web app only.

# Mobile apps roadmap for Android and iOS

**Proposed roadmap · 13 December 2026**

Open a session on your phone while an agent is working, read its output, answer a question in Chinese, and return to your laptop with the terminal layout intact. The agent keeps running even if the phone loses its connection or the OS closes the app.

The first native apps will connect to **remote sessions through an existing Outpost server**. The [machine owns the agent and its terminal](V3.md), and the server authorizes access. The phone needs a reachable server address. A desktop server listening only on `127.0.0.1` is local to that computer. Running shells, agents or a server on the phone is outside the first release.

## What works today

At Outpost commit `c30fc7b`, [outpost-protocol](../crates/outpost-protocol) and [outpost-vt](../crates/outpost-vt) built unchanged for both ARM64 device targets, including the [vendored Alacritty engine](../crates/alacritty_terminal). The builds produced Android ELF and iOS Mach-O object files inside Rust libraries. App linking, rendering, networking and input still need device testing.

To repeat the library builds, run these commands at the repository root with Rust 1.99.1.

```sh
rustup target add aarch64-linux-android aarch64-apple-ios
cargo build --locked --lib -p outpost-protocol -p outpost-vt --target aarch64-linux-android
cargo build --locked --lib -p outpost-protocol -p outpost-vt --target aarch64-apple-ios
```

## What to share

| Layer | Plan |
| --- | --- |
| Terminal and protocol | Reuse the Rust grid, escape sequence handling, scrollback, image placement and [checkpoint restore](../crates/outpost-vt/src/checkpoint.rs). Keep the remote machine responsible for answering terminal queries. |
| Client | Extract the remote parts of [Desktop's session service](../desktop/native/service/mod.rs) into a shared Rust crate as the first mobile client needs them. Keep the typed command and event channels, reconnect policy, flow control and rendering acknowledgements. Leave local shell discovery and local server startup on Desktop. |
| Rendering | Share [draw planning](../desktop/native/terminal/render.rs) and terminal behavior. Use the same grid for display, selection and search. Keep terminal bytes and per-cell work in Rust. |
| Interface | Start with a session list and one full-screen pane. Design navigation, gestures and keyboard controls for phones. Each OS supplies text input, secure credential storage, file pickers, notifications and lifecycle events. |

## Milestones

Estimates are cumulative for one experienced engineer with access to both device families, a Mac with Xcode and the Android SDK and NDK. Revisit them after the first two milestones.

### 1. Prove the renderer on both phones · 3–7 days

The [pinned GPUI fork](../desktop/Cargo.toml) includes an iOS backend and simulator example. It has no Android backend. Try adapting the Android implementation from [gpui-mobile](https://github.com/itsbalamurali/gpui-mobile/blob/391d8b5bf9803020cf6eba09c5d0758d21fd17f5/Cargo.toml), which targets `gpui-pre` and `gpui-pre-wgpu` 0.3.12. Its platform interfaces look similar, but compatibility with our fork remains unverified.

Replay one recorded terminal stream on an Android phone and an iPhone. Compare both screens with Desktop for cursor position, Chinese character widths, emoji, box drawing and inline images. Open the keyboard, rotate the device and resume after locking it.

**Continue with GPUI** if both phones render correctly, accept composed text and redraw after resume. If either backend fails these checks or requires a second long-lived GPUI fork, prototype Swift and Kotlin views over the same Rust core using [UniFFI](https://mozilla.github.io/uniffi-rs/latest/). Pass input and batched screen updates across that boundary.

### 2. Attach to a live session · 1–2 weeks

Use a test account on a reachable server. Open a running session, restore its checkpoint, consume live output and send a prompt. Acknowledge output after the viewer applies it. Disconnect during a restore and again during a send.

**Verify that the phone returns to the same running agent** with the correct screen and no duplicated input. If delivery is uncertain, show that state and let the user decide whether to retry.

### 3. Make the terminal usable every day · 3–5 weeks

Use the [mobile web tests](../tests/browser/mobile) as behavioral references. Exercise these cases on physical devices.

- **Compose `你好` with Pinyin.** Keep intermediate keystrokes local. Selecting a candidate must keep the draft open. Send a multiline prompt containing Chinese and emoji exactly once. Test hardware keyboards, Ctrl, Alt, Esc, Tab and arrow keys.
- **Scroll, select, copy and paste by touch.** Verify that a swipe in scrollback sends no input and that a terminal application requesting mouse events receives the intended gestures.
- **Open a 180-column desktop session on a narrow phone.** Preserve its geometry while viewing. Request [terminal control](../crates/outpost-machine/src/terminal.rs) only when the user chooses to interact. Return control to Desktop and verify the original dimensions.
- **Switch between Wi-Fi and cellular, lock the phone and terminate the app.** Reattach after the agent has produced more output. Verify that another viewer remains usable throughout.

### 4. Ship a private beta · 6–10 weeks

Support browser sign-in, secure token storage, account switching, session creation and resume. Add [Chat and pending approvals](CHAT.md), image paste, published file downloads and history search. Deliver optional push notifications for completed turns without relying on a background WebSocket. Tapping a notification should open the correct account and session. Refresh status on resume even when notifications are disabled.

**Test a complete handoff.** Start work on Desktop, approve a request from a phone, save a published file and find the conversation again after restarting the app. Verify that signing out or revoking access prevents an old notification from reopening the session.

### 5. Prepare for release · 2–4 months

Run signed builds on both platforms. Test accessibility, memory use during long scrollback and large transfers, battery use while idle, sustained output and recovery after OS termination. Compare the same workloads on a lower-end Android phone and an iPhone. Record the device models, OS versions and results before setting release thresholds.

Add both Rust target builds to CI and run the shared client tests against Desktop as well as mobile. Require a real-device pass on both platforms before publishing. The existing `npm run test:mobile` suite covers the web app only.

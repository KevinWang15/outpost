# Outpost 1.0.6

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.6-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.6-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.6-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.6-linux-amd64.run` or `Outpost-1.0.6-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.6` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.0.6

- **Reliable auto-delivery for agent-to-agent terminal messages.** Replaced the naive terminal input guard with a full VT escape tokenizer (`SS3`, `X10`/`SGR` mouse, `OSC`/`DCS`/`APC`, bracketed paste, and `CSI-u`), UTF-8-aware line-edit tracking (Backspace, `Ctrl+W`, `Alt+Backspace`), and turn-lifecycle synchronization (`Waiting` modals, `Working` transitions, `UserPromptSubmit`, and `Deliver now`). Scrolling, arrow keys, or answering approval prompts in an open tab no longer leaves future queued messages stuck.
- **Clear waiting-message status in Desktop and Web Terminal.** Queued delivery banners now explain why a message is paused (`manual mode`, `agent busy`, `paused for draft`, or `paused while typing`).
- **Hardened agent-to-agent reply capture & failure routing.** Terminal transcript reply matching now anchors on message body lines and picks the latest matching turn even on offset-0 fallback, ACP reply extraction splits unkeyed chunks across tool/thought boundaries, and delivery failures now notify terminal senders with a proper session reply instead of being dropped silently.

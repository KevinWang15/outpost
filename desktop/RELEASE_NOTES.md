# Outpost 1.0.3

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.3-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.3-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.3-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.3-linux-amd64.run` or `Outpost-1.0.3-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.3` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.0.3

- **Per-session TODO (scratch pad & pending prompts).** Every managed session now includes a quiet, server-persisted **Session TODO** panel accessible alongside **Write a message** in Native Desktop (right-click menu, pane menu, Edit menu), Web Terminal (toolbar & right-click menu), and Web UI (Machines & Chat session actions menu). Jot freeform notes in the scratch pad, queue multi-line follow-up prompts in auto-growing inputs, type any prompt directly into the live terminal or chat composer via **Type In**, and safely remove entries with a **Delete** popconfirm.
- **Native Desktop UI parity for proxies, providers, and machine/index health.** Proxy and 3rd-party provider pickers now distinguish loading, failed, and empty states instead of showing misleading placeholders, and Native Desktop surfaces actionable machine software issues, offline/unreachable machines, and history embedding/indexing problems (including one-click mirror fallback and installation dismissal) through an auto-hiding Home attention card, titlebar badge, and session form banners.

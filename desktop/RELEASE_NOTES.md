# Outpost 1.1.7

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.1.7-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.1.7-mac-x64.dmg` |
| Windows x64 | `Outpost-1.1.7-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.1.7-linux-amd64.run` or `Outpost-1.1.7-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.1.7` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.1.7

- **Max context window override:** Override the maximum context window for new sessions across all coding harnesses (for example `200k`, `500K`, or `1m`).
- **Session Info drawer:** Inspect structured session metadata, working directories, harness details, and verbatim storage keys directly in the native terminal.
- **Native image viewer improvements:** Right-click images in the file viewer to open a context menu and copy images directly to the clipboard.
- **Reliable Session TODO badges:** Keep tab TODO counts synced accurately across restarts, tab reopens, reconnects, and multi-pane layouts.
- **More reliable agent messaging and scheduling:** Route stopped-session deliveries through terminal mode by default, track Codex thread switches cleanly, and keep scheduled task updates concise and consistent.

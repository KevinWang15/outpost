# Outpost 1.0.12

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.12-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.12-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.12-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.12-linux-amd64.run` or `Outpost-1.0.12-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.12` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.0.12

- **Move between phone and desktop.** The active terminal resizes to the available screen. Switch back to Desktop to restore its grid. Pinch to zoom locally on your phone.
- **Start phone sessions explicitly.** Reconnecting to a stopped session leaves it stopped until you choose **Start session**.
- **Approve app sign-in on a touch screen.** The browser approval page uses larger controls and a neutral dark theme.

**Upgrade together.** Terminal and machine protocols are now version 2. Update the server, machine service and clients together. Save your work before restarting existing terminal processes. Saved conversations remain available.

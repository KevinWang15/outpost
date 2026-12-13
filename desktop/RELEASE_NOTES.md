# Outpost 1.0.11

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.11-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.11-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.11-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.11-linux-amd64.run` or `Outpost-1.0.11-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.11` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.0.11

- **Use OpenCode in Terminal and Chat.** Switch between the two views, resume the same conversation and find earlier OpenCode messages in History search.
- **Choose how to paste images.** Desktop and the web terminal prepare large images in the background. Choose Auto, Original or Optimized for bandwidth under Image paste quality.
- **Paste images more reliably on macOS.** Outpost now handles clipboard requests on the main thread.
- **Keep terminal colors enabled.** Outpost ignores an inherited `NO_COLOR` setting and still honors one you set explicitly for a session.
- **Test proxies over HTTPS.** The proxy test now uses the same CONNECT tunnel as a session and reports when a bypass rule sends the request directly.

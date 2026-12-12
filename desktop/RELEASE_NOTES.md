# Outpost 1.0.10

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.10-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.10-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.10-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.10-linux-amd64.run` or `Outpost-1.0.10-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.10` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.0.10

- **Search past conversations in the browser.** Open History search to find a message across your machines. Filter by agent or role, read the turns around a match, and jump straight to a passage in a long tool result.
- **Better history recall for agents.** Keyword and phrase searches can match across indexing boundaries. Mixed search combines text and meaning, including Chinese questions and queries in a different language from the conversation.
- **More reliable file downloads.** Desktop streams files to disk as they arrive. Large downloads can finish without tripping the terminal message rate limit.

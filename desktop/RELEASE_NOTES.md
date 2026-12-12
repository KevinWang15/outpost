# Outpost 1.0.9

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.9-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.9-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.9-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.9-linux-amd64.run` or `Outpost-1.0.9-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.9` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.0.9

- **More reliable session messages.** Outpost records each completed delivery and its reply together, recovers pending messages after a restart, and ignores late acknowledgements for finished turns.
- **Safer terminal delivery.** Incoming messages wait while you're typing. Outpost checks the submitted prompt against the transcript so a fast reply or a similar earlier question doesn't lead to a missing or incorrect answer.
- **Provider selection in Chat.** Pi and omp keep the selected provider when a built-in model has the same name. Antigravity uses the configured Gemini provider without changing your regular CLI settings.
- **Faster session setup.** Run `outpost .` or `outpost DIR` to start in a project directory. The interactive setup now lets you choose a provider and proxy and preview the session before creating it.

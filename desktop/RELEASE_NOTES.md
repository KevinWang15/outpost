# Outpost 1.1.10

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.1.10-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.1.10-mac-x64.dmg` |
| Windows x64 | `Outpost-1.1.10-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.1.10-linux-amd64.run` or `Outpost-1.1.10-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.1.10` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.1.10

- **Per-session reasoning effort override:** Optionally set a reasoning effort override (such as `off`/`none`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`) per session across all supported coding harnesses in both Terminal and Outpost Chat, available in Web, Desktop, Mobile, Session Info, `outpost new --reasoning-effort`, and the machine TUI.
- **ACP reasoning effort control for Codex and Pi:** Outpost Chat now exposes and switches reasoning effort (`thought_level`) natively for Codex and Pi alongside Claude Code, Kimi, DeepSeek, Antigravity CLI, omp, and OpenCode, with automatic `none`↔`off` synonym mapping and graceful fallback on unsupported levels.

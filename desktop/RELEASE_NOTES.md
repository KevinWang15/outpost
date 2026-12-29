# Outpost 1.1.11

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.1.11-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.1.11-mac-x64.dmg` |
| Windows x64 | `Outpost-1.1.11-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.1.11-linux-amd64.run` or `Outpost-1.1.11-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.1.11` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.1.11

- **Urgent `alert_user` MCP notifications:** Managed coding sessions can now send prominent, persistent, screen-interrupting alerts strictly for genuinely time-sensitive events (such as emerging production incidents or expiring approval links like `npm publish`), choosing from 4 visual & audio styles (`incident`, `approval`, `warning`, `spotlight`), with clickable URL/Copy Link/Jump to Session actions, a dedicated **Urgent agent alerts** toggle + live style previews in Desktop Settings, Activity Log/webhook delivery, and Mobile foreground banners.
- **Codex custom provider fixes:** High `context_window` overrides now synthesize a content-addressed `model_catalog_json` (preserving Codex's fallback prompt) so Codex no longer clamps custom models to 258K, and 3rd-party Codex providers automatically pass `features.apps=false` to avoid ~85K of unused ChatGPT Apps tool schema bloat.
- **Standalone `outpost-history-manager` tool:** New opt-in standalone crate (`crates/outpost-history-manager`) for inspecting transcript disk footprint vs. `history.sqlite` embeddings and safely pruning old/unwanted sessions across Windows and WSL.

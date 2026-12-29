# Outpost 1.1.12

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.1.12-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.1.12-mac-x64.dmg` |
| Windows x64 | `Outpost-1.1.12-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.1.12-linux-amd64.run` or `Outpost-1.1.12-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.1.12` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.1.12

- **Session templates (Web & Outpost Desktop):** Save any New Session configuration as a reusable template via the **Save as template** link next to **Create session** / **Create and open**, apply saved templates from **Use a template** at the top of New Session, and create/edit/duplicate/delete templates on the web (with a shared session form component across New Session and Template Editor).
- **Optional Liquid variables & `change-case` filters:** Template fields optionally support Shopify/Jekyll Liquid pipe expressions (such as `{{ name | upcase | truncate: 10 }}` or `{{ repo | kebabCase }}`) and all 12 `change-case` transforms. Outpost auto-extracts unique variable metadata and prompts for variable values with a live preview when applying parameterized templates.
- **Urgent `alert_user` audio & custom badge polish:** Upgraded urgent alert audio effects with balanced, loudness-normalized studio sound effects and added optional custom `badge` labels to `alert_user`.

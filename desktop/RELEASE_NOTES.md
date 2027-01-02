# Outpost 1.1.13

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.1.13-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.1.13-mac-x64.dmg` |
| Windows x64 | `Outpost-1.1.13-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.1.13-linux-amd64.run` or `Outpost-1.1.13-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.1.13` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.1.13

- **Human-user parity for Outpost MCP session tools:** Managed agents can now discover installed tools, providers, proxies, templates, and directories via `list_session_options`, create or fork sessions via `start_session` with full launch parity (CLI `args` such as `--dangerously-skip-permissions`, `model`, `context_window`, `reasoning_effort`, `mode`, `instructions`, `env`, `mcp_servers`, `provider`/`proxy`, `delivery`, saved templates + Liquid variables, `fork_from`/`fork_branch`, `copy_from`, and optional first `message`), and manage peer sessions with `update_session` (including `restart`/`reclaim`), `stop_session`, `new_conversation`, and `delete_session` (with self-termination guards).
- **Windows terminal launch fix with custom args:** Launching coding tools on Windows with custom session `args` (such as Claude Code with `--settings` JSON) now invokes resolved binaries directly instead of routing through `cmd.exe`, preventing quote-escaping corruption.
- **Native Desktop & Web UI polish:** Centered shortcut-opened Split menu with first-item pre-focus, solid menu focus highlights and `KeyDown` Enter/Space commit (eliminating arrow-key rollover misfires), wrapped & viewport-clamped tooltips/toasts/error bar without overlap or overflow, and single-line `Waiting for answer` activity badges in the web sessions table.

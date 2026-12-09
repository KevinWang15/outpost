# Outpost 2.0.0

Outpost 2.0 is a complete pure-Rust rewrite of the server, machine service, and native desktop terminal — eliminating the Node.js runtime from all backend, machine, and terminal processes for lower latency, true multi-threaded concurrency, and dramatically lower CPU and memory usage.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-2.0.0-mac-arm64.dmg` |
| Intel Mac | `Outpost-2.0.0-mac-x64.dmg` |
| Windows x64 | `Outpost-2.0.0-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-2.0.0-linux-amd64.run` or `Outpost-2.0.0-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-2.0.0` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What changed

- **Pure-Rust backend & machine service (zero Node.js runtime).** Rewrote `outpost-server` (Axum + SQLite + native multi-threaded history indexing & local ONNX/Candle embeddings + embedded web client) and `outpost-terminal` (native PTY daemon, Checkpoint v1 VT emulator, pure-Rust ACP adapters for Codex, Antigravity CLI, Claude Code, Kimi Code, DeepSeek Harness, Pi, omp, and Nex, loopback proxy tunnel, and native X11/macOS/Windows clipboard) into single standalone Rust binaries with no Node.js or runtime dependencies.
- **Unified POSIX software installers & login PATH.** Consolidated all 8 coding harness and ACP chat-agent installers into a single canonical definition, fixing login `PATH` resolution (`~/.local/bin`, etc.) across SSH, WSL, and local POSIX hosts and surfacing clearer diagnostic errors on install failures.
- **Lower idle CPU & faster indexing.** Fixed a HistoryHub continuation re-poll loop, removed redundant filesystem canonicalization in transcript scans, and bounded machine service Tokio/Rayon thread pools.
- **Native GPUI terminal polish.** Truncation-only tab title tooltips with an upgraded GPUI fork, removed noisy tab-close button hints, and symmetric `outpost://` protocol handler registration across Standalone and All-in-One Windows installers.
- **Consistent standalone MCP & cleaner Antigravity CLI sessions.** Enabled `list_machines` and `list_sessions` consistently in standalone SSH MCP mode, and stopped pre-allocating empty Antigravity CLI conversations via `agy acp` so `agy` runs its own default-project startup cleanly and binds conversations on the first turn.

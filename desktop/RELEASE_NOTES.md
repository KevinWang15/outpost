# Outpost 1.0.0

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.0-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.0-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.0-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.0-linux-amd64.run` or `Outpost-1.0.0-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.0` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## Highlights

- **Pure-Rust server, machine service, and native desktop terminal.** Single-binary Rust server (`outpost-server` with embedded web UI, SQLite WAL storage, and native multi-threaded history indexing + local ONNX/Candle embeddings), static/standalone `outpost-terminal` PTY & ACP machine daemon, and GPU-accelerated native GPUI desktop terminal (`Outpost Desktop` and `Outpost` All-in-One).
- **7 coding tools supported out of the box.** Run Claude Code, Codex, Kimi Code, DeepSeek Harness, Antigravity CLI, Pi, and omp across local machines, WSL, SSH hosts, and outbound NAT-traversal machines — in native terminals, browser terminals, or shared ACP Chat channels.
- **Persistent sessions & cross-machine history recall.** Sessions survive disconnects and laptop restarts, with Checkpoint v1 terminal restore, inline image previews, native OS clipboard image paste, bidirectional file transfers, scheduled follow-ups, and a built-in `outpost` MCP server for searching past conversations across tools and machines.
- **Custom model providers & proxies.** Configure 3rd-party model providers (Anthropic, OpenAI Responses, OpenAI Chat Completions, and Google Gemini) and per-session HTTP CONNECT / SOCKS5 proxies with owner-only credential storage.

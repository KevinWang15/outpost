# Outpost 1.0.7

Outpost includes the native terminal, local server, Node.js, and machine service. Open the app to start or reconnect to your server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.7-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.7-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.7-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.7-linux-amd64.run` or `Outpost-1.0.7-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The Debian packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.3.12` download for macOS or Windows if you already have an Outpost server. The eight `outpost-terminal-*` files are machine service 3.0.16 for remote machines. Outpost installs these automatically. `SHA256SUMS` covers every download.

## What changed

- **First-class 3rd-party model providers.** Define custom model endpoints (Anthropic, OpenAI Responses, OpenAI Chat Completions, and Google Gemini) per machine with owner-only API token storage, optional **Skip TLS certificate verification** (including automatic peer CA bundling for Rust, Go, Python, and Node/Bun harnesses), per-tool protocol compatibility enforcement, and full management in both the web UI and Outpost Desktop across all 8 harnesses.
- **Fluid Windows & WSL terminals.** Enabled `TCP_NODELAY` on both WebSocket ends, moved local history ONNX embeddings onto a dedicated worker thread, and cached/yielded machine history catalog scans so background indexing never stalls interactive typing.
- **Smoother Windows All-in-One & WSL setup.** Starts the bundled local server asynchronously with an inline spinner and suppressed startup connection errors, embeds the Windows app icon, uses plugin-local MCP launchers for Kimi Code and omp on Windows, no longer requires Bash for native Windows sessions, and supports an optional Linux **User** on WSL targets via **Add a machine → Add local WSL**.
- **Desktop session controls.** Added **Stop coding tool** to tab, pane, and terminal context menus, preserved full machine names containing middle dots in Edit session, and handled replayed sign-in callbacks idempotently.

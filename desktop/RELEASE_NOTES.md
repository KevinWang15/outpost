# Outpost 1.0.8

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.8-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.8-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.8-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.8-linux-amd64.run` or `Outpost-1.0.8-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.8` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.0.8

- **Soft word-wrapping in Session TODO & multiline inputs.** Upgraded GPUI's `TextBox` and `AutoGrowInput` so pending prompts, scratch pads, and compose inputs soft-wrap and grow vertically by visual lines (with visual-row cursor/selection navigation and vertical scrolling once capped at `max_rows`). Clicking the empty Pending prompts placeholder now immediately adds and focuses a new prompt in both Desktop and Web.
- **Local terminal tab titles & live SSH job fallback.** Layered local tab titles (`OSC 0/2` → active SSH/foreground job → shell default) so exiting TUIs like `codex` that clear the title with an empty `OSC 0;\x07` or `ResetTitle` restores the active `ssh user@host` job (across PowerShell, `cmd.exe`, WSL2, macOS, and Linux) instead of leaving a blank tab.
- **Clean borderless floating toasts on macOS.** Fixed GPUI's macOS panel backend to use `NSWindowStyleMask::Borderless`, true `clearColor`, `hasShadow = NO`, and `hidesOnDeactivate = NO` for native toast overlays — removing the unwanted rounded macOS Tahoe outer bubble/rim and keeping background notifications visible across apps.
- **Improved MCP history search prompt guidance.** Updated Outpost MCP instructions so coding agents start with `search_history` across enrolled machines and coding tools whenever prior context is missing.

# Outpost 1.0.2

Outpost is a batteries-included manager for terminal AI coding agents — built in pure Rust for low latency, native multi-threaded performance, and minimal resource usage, with zero Node.js runtime dependencies.

Open the app to start or reconnect to your local server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.2-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.2-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.2-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.2-linux-amd64.run` or `Outpost-1.0.2-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The `.deb` packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.0.2` download for macOS or Windows if you already have an Outpost server. The six `outpost-terminal-*` files are standalone native machine service binaries for remote machines (Linux x64/arm64 static musl, macOS arm64/x64, and Windows x64/arm64). Outpost installs these automatically. `SHA256SUMS` covers every download.

## What's new in 1.0.2

- **Complete Kitty inline-image rendering & scrollback fidelity.** Fixed Kitty (`C=1`) placements in both the Web and native Desktop terminals now render their full height across bottom-edge scroll-ins and `EL 2K` line-clear redraws (eliminating the half-black Kimi Code image bug without needing a resize), stay visible and interactive when scrolled into scrollback, preserve non-blank text and colored overlays, honor Kitty `d=a`/`d=A` vs `d=i`/`d=I` scrollback deletion scopes, and support Kitty `y=`/`h=` vertical source cropping end-to-end through Checkpoint v1.
- **Reliable Kimi Code custom provider configuration.** Fixed Kimi session creation so 3rd-party model providers apply cleanly on first launch without pre-allocating a first-party session, validated explicit model requirements for Kimi custom providers, and surfaced the active provider and effective model across session creation, settings, and session lists.

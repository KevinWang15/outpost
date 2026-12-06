# Outpost 1.0.4

Outpost includes the native terminal, local server, Node.js, and machine service. Open the app to start or reconnect to your server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.4-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.4-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.4-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.4-linux-amd64.run` or `Outpost-1.0.4-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The Debian packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.3.9` download for macOS or Windows if you already have an Outpost server. The eight `outpost-terminal-*` files are machine service 3.0.13 for remote machines. Outpost installs these automatically. `SHA256SUMS` covers every download.

## What changed

- Add this computer in one click. Local machine software installs automatically, and new Windows workspaces support native Windows sessions.
- Paste clipboard images into managed coding sessions. Submitted Kimi images display in the terminal, and opening an image preview keeps it at a stable size from the first frame.
- Search activity with a full-width search box. Combine activity types, severity, and editable field filters in a shareable URL, and manage webhooks in their own view.

**Upgrading a standalone server.** Update your server to this release before enrolling new machines. Earlier servers may still request a retired machine-service URL.

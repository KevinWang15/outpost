# Outpost 1.0.6

Outpost includes the native terminal, local server, Node.js, and machine service. Open the app to start or reconnect to your server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.6-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.6-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.6-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.6-linux-amd64.run` or `Outpost-1.0.6-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The Debian packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.3.11` download for macOS or Windows if you already have an Outpost server. The eight `outpost-terminal-*` files are machine service 3.0.15 for remote machines. Outpost installs these automatically. `SHA256SUMS` covers every download.

## What changed

- **First-class Windows WSL support.** Fresh Windows workspaces automatically onboard both the native Windows machine and your default WSL distribution over `wsl.exe` without SSH, and keep the WSL distribution alive while connected. You can also add additional distributions from **Add a machine → Add local WSL**.
- **Persistent desktop alerts.** Outpost Desktop shows floating notification toasts (with optional sound) when a session needs attention or finishes, letting you jump straight back to that session.
- **Smoother desktop tabs & inline images.** Dragging and tearing off tabs stays flush and steady, inline terminal images recover across transient failures and reconnects, and headless Linux machines warn when image clipboard packages are missing.
- **Larger files & easier CLI access.** Published files and chat attachments now support up to 256 MiB, and the `outpost` machine CLI is exposed in user bin directories and Desktop terminals.

# Outpost 1.0.5

Outpost includes the native terminal, local server, Node.js, and machine service. Open the app to start or reconnect to your server on port 6620. Closing the terminal leaves the server running.

## Choose a download

| Platform | Bundled Outpost installer |
| --- | --- |
| Apple silicon Mac | `Outpost-1.0.5-mac-arm64.dmg` |
| Intel Mac | `Outpost-1.0.5-mac-x64.dmg` |
| Windows x64 | `Outpost-1.0.5-windows-x64.exe` |
| Ubuntu Desktop 24.04+ | `Outpost-1.0.5-linux-amd64.run` or `Outpost-1.0.5-linux-arm64.run` |

On macOS, open the DMG and drag Outpost into Applications. You can use `~/Applications` for a per-user installation. Both Mac editions are signed with Developer ID and notarized by Apple. ZIPs are also available.

On Windows, run the installer as your regular user, then launch Outpost from Start. Windows may display a SmartScreen prompt. On Ubuntu, run `sh ./filename.run` from the download folder to install for your account. The Debian packages support system-wide installs.

**Standalone terminal.** Choose an `Outpost-Desktop-1.3.10` download for macOS or Windows if you already have an Outpost server. The eight `outpost-terminal-*` files are machine service 3.0.14 for remote machines. Outpost installs these automatically. `SHA256SUMS` covers every download.

## What changed

- Hosted servers send account email through SMTP, a webhook to your own service, or EngageLab, chosen with `OUTPOST_EMAIL`. For a trial only you use, `OUTPOST_EMAIL=log` writes each link to the server log instead. [Account email](https://github.com/KevinWang15/outpost/blob/main/docs/HOSTING.md#account-email)
- Pasting an image into a coding tool that can't take it from the clipboard, such as Antigravity CLI or Nex, now saves the image on the machine and pastes its path. Clipboard paste falls back the same way when the machine can't offer the image.
- A new [Get Outpost](https://github.com/KevinWang15/outpost/blob/main/docs/GET-OUTPOST.md) guide explains the downloads and how to host a server for machines behind NAT with the published container image.

**Upgrading a hosted server.** Set `OUTPOST_EMAIL` before you upgrade: a hosted server on a public address no longer starts without it. An EngageLab setup needs `OUTPOST_EMAIL=engagelab`, and `ENGAGE_LAB_FROM_EMAIL` is now `OUTPOST_EMAIL_FROM`.

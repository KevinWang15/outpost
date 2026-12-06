# Outpost

Outpost includes the native terminal, the local server, Node.js and the machine service binaries.

- **macOS** — Open the DMG for your Mac (Apple silicon or Intel) and drag **Outpost** into the Applications folder in your home directory (`~/Applications`). Create that folder in Finder if needed. The Applications shortcut in the DMG is available for a shared install.
- **Windows** — Run the x64 installer and launch Outpost from Start. New installations run the server and machine service under your Windows account. Node.js and npm are included. An upgrade with an existing bundled WSL workspace continues to use that workspace.
- **Ubuntu Desktop (24.04 or later)** — Download the `.run` installer for your architecture. In the download folder, run `sh Outpost-VERSION-linux-ARCH.run` as your regular user, then open **Outpost** from the applications menu. Re-run the installer to upgrade, or add `--uninstall` to remove the app and keep your workspace. The `.deb` is available for administrators who want a system-wide install.

Open **Outpost**, then choose **Add local server** to connect. The app reuses a local Outpost server on `127.0.0.1:6620` or starts its bundled server when the port is free. Quitting the terminal leaves the server running. After restarting your computer, open Outpost to start it again.

The server stores your data in `~/.outpost` in the account running the server, including `%USERPROFILE%\.outpost` for native Windows workspaces. Saved server connections and browser sign-in are shared with the standalone terminal. Coding agents are installed separately.

The macOS preview is ad-hoc signed. If Gatekeeper blocks it, use **System Settings → Privacy & Security → Open Anyway** after the first launch attempt. The unsigned Windows installer may show a SmartScreen prompt. The release includes a SHA-256 checksum for each download.

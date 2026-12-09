# Outpost

Outpost includes the native GPUI terminal, the native Rust local server (`outpost-server` with embedded web UI), and all 6 static/native Rust machine service binaries (`outpost-terminal`). No Node.js or Bun runtime is required.

- **macOS** — Open the DMG for your Mac (Apple silicon or Intel) and drag **Outpost** into the Applications folder in your home directory (`~/Applications`). Create that folder in Finder if needed. The Applications shortcut in the DMG is available for a shared install.
- **Windows** — Run the x64 installer and launch Outpost from Start. The server and machine service run natively under your Windows account. Coding agents use their native installers; only npm-only agents (such as `pi`) require user-installed Node.js/npm.
- **Ubuntu Desktop (24.04 or later)** — Download the `.run` installer for your architecture. In the download folder, run `sh Outpost-VERSION-linux-ARCH.run` as your regular user, then open **Outpost** from the applications menu. Re-run the installer to upgrade, or add `--uninstall` to remove the app and keep your workspace. The `.deb` is available for administrators who want a system-wide install.

Open **Outpost**, then choose **Add local server** to connect. The app reuses a local Outpost server on `127.0.0.1:6620` or starts its bundled `outpost-server --supervise-local` when the port is free. Quitting the terminal leaves the server running. After restarting your computer, open Outpost to start it again.

The server stores your data in `~/.outpost` (`outpost.sqlite` and `history.sqlite`) in the account running the server, including `%USERPROFILE%\.outpost` for native Windows workspaces. Saved server connections and browser sign-in are shared with the standalone terminal. Coding agents are installed separately.

The release workflow signs the Mac installers with Developer ID (Hardened Runtime, no JIT entitlement) and staples Apple’s notarization ticket to the DMG and the app inside the ZIP. The unsigned Windows installer may show a SmartScreen prompt. The release includes a SHA-256 checksum for each download.

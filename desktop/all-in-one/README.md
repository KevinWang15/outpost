# Outpost

Outpost includes the native terminal, the local server, Node.js and the machine service binaries.

- **macOS** — Open the DMG for your Mac (Apple silicon or Intel) and drag **Outpost** onto **Applications**. If you keep both editions, place one in a separate folder, such as `~/Applications`, so both copies of `Outpost.app` are available.
- **Windows** — Run the x64 installer and launch Outpost from Start. New installations run the server and machine service under your Windows account. Node.js and npm are included. An upgrade with an existing bundled WSL workspace continues to use that workspace.
- **Ubuntu** — Install the `.deb` for your architecture with `sudo apt install ./Outpost-VERSION-linux-ARCH.deb`, then open Outpost from the applications menu.

Open **Outpost**, then choose **Add local server** to connect. The app reuses a local Outpost server on `127.0.0.1:6620` or starts its bundled server when the port is free. Quitting the terminal leaves the server running. After restarting your computer, open Outpost to start it again.

The server stores your data in `~/.outpost` in the account running the server, including `%USERPROFILE%\.outpost` for native Windows workspaces. Saved server connections and browser sign-in are shared with the standalone terminal. Coding agents are installed separately.

The macOS preview is ad-hoc signed. If Gatekeeper blocks it, use **System Settings → Privacy & Security → Open Anyway** after the first launch attempt. The unsigned Windows installer may show a SmartScreen prompt. The release includes a SHA-256 checksum for each download.

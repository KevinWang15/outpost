# Outpost All-in-One

Install the DMG for your Mac (Apple silicon or Intel), or the x64 installer for Windows. Each package includes Outpost Desktop, Node.js, the local Outpost server, its web interface and machine service binaries. Windows runs the server in your default x64 WSL 2 distribution. Use a glibc distribution such as Ubuntu with localhost forwarding enabled. Run `wsl --list --verbose` to check its version.

Open **Outpost All-in-One**, then use **Add local server** in Desktop to connect on first use. On every launch, the app checks `http://127.0.0.1:6620`. It reuses a running local Outpost server, including one you installed separately. When the port is free it starts the bundled server in local mode. If another service owns the port, the app reports the conflict.

Quitting the terminal leaves the server running. After a computer restart, opening All-in-One starts it again. On macOS the server stores its data in `~/.outpost`. On Windows it uses the same path inside WSL. Desktop shares saved server connections and browser sign-in with standalone Outpost Desktop. Coding agents are installed separately.

The macOS preview is ad-hoc signed. If Gatekeeper blocks it, use **System Settings → Privacy & Security → Open Anyway** after the first launch attempt. The unsigned Windows installer may show a SmartScreen prompt. The release includes a SHA-256 checksum for each download.

# Outpost machine service 3.0.16

Version 3.0.16 ships with Outpost 1.0.7. It adds first-class 3rd-party model providers across all 8 coding harnesses (with owner-only API token storage, protocol compatibility validation, and Skip TLS certificate verification via content-hashed peer CA bundles), plugin-local MCP launchers for Kimi Code and omp on POSIX and Windows, native Windows session launches without requiring Bash, and cached/cooperative history catalog scanning to keep terminal I/O responsive.

# Outpost machine service 3.0.15

Version 3.0.15 shipped with Outpost 1.0.6. It exposes the `outpost` CLI in user bin directories, holds a windowless Windows-side WSL keepalive when running inside WSL2, reports non-blocking warnings for missing headless Linux clipboard packages, and raises published file and chat attachment limits to 256 MiB. All eight machine binaries and their checksums are attached to the official Outpost release.

# Outpost machine service 3.0.14

Version 3.0.14 shipped with Outpost 1.0.5. Image paste into Antigravity CLI and Nex terminals saves the image on the machine and pastes its path, and clipboard paste in other coding tools falls back to the same when the machine can't offer the image.

# Outpost machine service 3.0.13

Version 3.0.13 shipped with Outpost 1.0.4.

# Outpost machine service 3.0.12

Managed Kimi Code sessions use Kitty graphics by default so submitted images appear in both fullscreen and regular mode. Restart the session's terminal process after updating the machine service to apply its new environment.

# Outpost machine service 3.0.11

Windows sessions launch npm-installed coding tools through their Node entry point. Codex receives its MCP configuration with the original quotes and paths. Consecutive screenshots respect the Codex composer’s paste-key repeat interval.

# Outpost machine service 3.0.10

- Windows x64 and ARM64 accounts can enroll from Windows PowerShell, run managed ConPTY sessions and reconnect at sign-in. Choose **Run setup on the machine → Windows · PowerShell** in the machine wizard.
- Image paste offers pixels to the target clipboard and replays the coding tool’s paste shortcut. An unread image leaves the draft alone. Use **Paste image as file path** to insert a filename.

# Outpost machine service 3.0.9

Linux builds are available for x64 and arm64 with glibc or musl. macOS builds are available for local Outpost on Apple silicon and Intel. Machine nodes and native terminal workers use protocol 11. ACP chat hosts use protocol 3.

- Outpost Desktop and the web terminal display direct Kitty PNG previews from Codex and fullscreen Kimi Code. Regular-mode Kimi Code, Pi and omp continue to use iTerm2 images.
- Machines store proxies for their sessions' coding tools: HTTP CONNECT, optionally over TLS, or SOCKS5. A session set to one gets `HTTPS_PROXY` and related variables for a CONNECT listener on `127.0.0.1` that its terminal service or chat host opens for its lifetime. Tunnels pass bytes through unread.
- Terminal viewers can upload files to their session, written to disk as they arrive, up to 512 MiB each. Outpost Desktop and the web terminal offer it when files are dropped on an Outpost session.
- Managed native image paste uses an isolated clipboard. Codex, Claude Code, Kimi, Pi and omp can attach screenshots on headless Linux machines with Xvfb and Python GTK 3 installed.
- ACP terminal viewers can add or remove images in their own draft and send them with Enter. Paste image as file path is available explicitly.

- Native terminal workers accept a scrollback line limit or unlimited history from Outpost Desktop. The default is 10,000 lines. Each viewer restores the amount it requests. Opening a viewer with a smaller limit preserves the history available to other viewers.
- A running worker keeps its scrollback in memory while every viewer is disconnected. Restarting the worker clears its terminal history. Restart workers from an earlier release to use the new scrollback settings.

- **Connect over SSH** checks the execution account and selected tools, transfers the verified service and opens the machine protocol on SSH stdin and stdout. SSH bastions and offline tool packages are supported.
- **Run setup on the machine** enrolls a supervised outbound connection with a single-use code. The same node handles terminal attachments, files, ACP, Chat, schedules and history.
- If an outbound enrollment is interrupted, rerunning setup with the same server and machine completes the original claim. Status shows a pending enrollment until setup finishes.
- Terminal and Chat sessions expose the same Outpost MCP tools for file transfer and agent communication.
- Each Linux account has one enrollment, kept in its `~/.outpost`. Use `outpost-terminal status` to inspect it and `outpost-terminal unenroll` to release it. Closing an attachment leaves the session running on its machine.
- Session status stays available when a coding tool exits during a status check.
- Codex names its own conversations. A new Codex session gets its conversation ID with its first prompt.

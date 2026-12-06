# Outpost Desktop 1.3.8 preview

Outpost Desktop connects to sessions on your machines and opens local shells alongside them in tabs and split panes.

- Add a server using its hostname and optional port. Outpost uses HTTPS first and can fall back to HTTP for a server on this computer.
- When Outpost is running locally on port 6620, Desktop offers to add it from the home screen.
- Outpost Desktop is one native program: it no longer bundles Node.js, and its installer is about half the size.
- Each split pane has a drag handle, a zoom or restore button, an actions menu and a close button. The menu can move a live pane to a tab or another window. Double-click a divider to make its panes equal again.
- Windows uses a single title bar with native minimize, maximize, restore and close controls. The installed application and shortcuts use the Outpost icon. The Windows package includes its C runtime.
- Local shells and managed terminals open at their pane's measured size, including in split panes.
- Managed terminals attach screenshots to the current draft. Local shells use the system clipboard shortcut of the foreground program. On macOS, ⌘V and Ctrl+V use the same image-aware paste action.
- Codex displays a thumbnail above its pasted image marker. Outpost also supports iTerm2 previews from Kimi Code and direct Kitty previews in Kimi Code's fullscreen mode.
- Terminal settings offers a line limit or unlimited scrollback for local shells and machine terminals. Running machine terminals keep recording while Desktop is disconnected.
- Switching accounts on the same server closes the previous account’s panes and clears its recent sessions. Renewing the same login keeps its panes open.
- The new-session form shows which tools a machine still needs and when a server account needs to sign in again.
- Open the installed app from the download page, your workspace or a session with the same server link. A session opens in its existing pane even after you renew your app login.
- An open terminal can share an agent with Chat. Sessions started in Chat open an interactive transcript with prompts and approvals, including DeepSeek Harness on enrolled machines.
- **Sessions:** **Connect → Outpost Desktop** on the website, or **Outpost
  sessions** in the app, opens a session in a tab or split. Closing a tab
  disconnects; the session keeps running on its machine.
- **Edit session…** and **Fork Outpost session…** are in every Outpost session's tab menu, terminal right-click menu and pane actions menu.
- **Manage proxies** beside the session form's **Proxy** field adds, edits and removes the proxies of the form's machine.
- Drop files on an Outpost session to paste their paths on this computer, or to upload them to the session's machine and paste their paths there.
- The file viewer previews Markdown and text files, and PDF and HTML files in the system's web view. An HTML page runs sandboxed, and its links open in your browser.
- Drag a tab to move its entire layout, or drag a pane header to move one terminal. Drop at a pane edge to split, on a tab strip to insert, or outside the workspace to open a window. Drag its tab to dock it again. Dragging empty title-bar space moves the window. Escape cancels the drag.
- Click **+** in the title bar to choose a local shell or an Outpost session. You can connect a server from the same menu. ⌘T on macOS and Ctrl+Shift+T on Windows open the default local shell directly.
- **Machines:** choose **Machines ↗** next to a signed-in server to manage its machines in your browser. Chat is available in that workspace’s sidebar.
- Browser and Desktop attach through their Outpost server. Both support image paste, published files and reconnect on SSH and outbound machines.
- **Terminal engine:** GPUI draws Alacritty cells. Managed sessions retain their history on the machine when the desktop disconnects.

## Install

- **Apple silicon Mac:** download `Outpost-1.3.8-mac-arm64.dmg`.
- **Intel Mac:** download `Outpost-1.3.8-mac-x64.dmg`.
- **Windows x64:** download `Outpost-1.3.8-windows-x64.exe`.

On macOS, drag Outpost to Applications and open it once. These previews have no Developer ID signature or notarization; after the first launch attempt, use **System Settings → Privacy & Security → Open Anyway** if macOS blocks the app. Windows may show **SmartScreen → More info → Run anyway**. `SHA256SUMS` lists the artifact checksums.

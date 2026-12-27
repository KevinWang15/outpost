---
title: Desktop & Web Terminals
section: Core Concepts
order: 40
summary: Master Outpost Desktop split panes, search, scrollback, clipboard, image paste, interactive SSH bridge, and the web terminal.
---

# Desktop & Web Terminals

Outpost Desktop and the web terminal attach to the same running session on its machine. The bundled app includes the native terminal on macOS, Windows, and Ubuntu Desktop.

## Outpost Desktop

Open a local shell beside a managed agent or sign in to several Outpost servers and use the session picker to search across them. The home screen lists recent sessions with their machine and server.

### Tabs and split panes

- **New tabs (`+`)**: Click **+** in the title bar to pick any configured local shell profile or choose **Outpost session…** to connect or create a remote session. Drag tabs to reorder them or pull a tab out into its own window.
- **Split pane chooser**: Every way of splitting opens the same chooser menu as **+**, so you can open any local shell profile or an **Outpost session…** directly into the new split. You can split from the toolbar **Split** button (left-click to split side by side, right-click to split top and bottom), keyboard shortcuts (`Ctrl+Shift+D` / `Cmd+D` side by side, `Ctrl+Alt+D` / `Cmd+Shift+D` top and bottom), the pane **···** menu, a tab right-click menu, or the terminal context menu.
- **Drag panes**: Drag any pane header or tab to split another pane. A cursor-following preview pill and contextual drop overlay show exactly where the pane will land (left, right, top, bottom, or as a new tab).
- **Reopen all tabs from last session**: Right-click the title bar where there are no tabs and choose **Reopen all tabs from last session**, as in a browser. The tabs come back in their order, with their names and splits. Outpost sessions attach again to the sessions still running on their machines, and local shells start again in their profile, in your home directory. Each window of the last session reopens; the first one's tabs join the window you clicked in. The record is kept while Desktop runs, so it also survives a crash. It can be reopened once.
- **Edit or fork an Outpost session**: Right-click an Outpost session's tab or terminal, or open its pane's **···** menu. **Edit session…** changes its settings, as the web's does. **Fork Outpost session…** opens New session filled in from it, as the web's **Fork** does, optionally on a new Git branch in its own worktree. See [Forking a session](03-sessions.md#forking-a-session).
- **Go to a tab by number**: As in a browser, `Ctrl+1` to `Ctrl+8` (`Cmd+1` to `Cmd+8` on macOS) switch to that tab, and `Ctrl+9` (`Cmd+9`) to the last one. On Windows and Linux, `Alt` with a number works too.
- **Quick switcher**: Press `Ctrl+Shift+P` (`Cmd+P` on macOS) to search and switch between open panes and remote sessions, ordered by most recently used.
- **Recent sessions**: The home page lists the sessions you opened lately, each with its machine and server in small text. Use **Filter by** to show only one server's or one machine's sessions.

### Terminal search

Press `Ctrl+Shift+F` (`Cmd+F` on macOS) in Outpost Desktop, or `Ctrl+F` (`Cmd+F`) in the Web terminal, to open the iTerm2-style find bar:

- Incremental highlighting across both the visible viewport and full scrollback history.
- Toggle **Match case**. Outpost Desktop also has **Match whole word** and **Use regular expression**.
- Step through matches with `Enter` / `Shift+Enter` or the previous/next buttons; press `Esc` to close and return focus to the terminal.

![Searching for ledger in the native terminal and stepping through the matches](../images/desktop-find.gif)

### Scrollbar and scrollback

- An iTerm2-style overlay capsule scrollbar appears when scrolling or hovering near the right edge of a pane and auto-hides when idle.
- Drag the thumb for smooth scrubbing through deep scrollback histories (configurable under **Scrollback history** in **Terminal settings**, including **Unlimited**).
- Keyboard scrollback shortcuts let you jump by page, line, or straight to the top/bottom of history.

### Status indicators, bells, and reconnect

- **Live status badges (OSC 7501)**: Both managed Outpost sessions and local shell panes display live working, waiting, and turn-finished badges in tabs and pane headers whenever a running program emits OSC 7501 status updates.
- **Quieter active bells**: Terminal bell indicators on the currently active pane automatically clear after 2 seconds (or immediately when you start typing), while bells in background panes stay visible until you switch back to them.
- **Clean reconnect**: When a remote connection drops or you reload a pane (`Ctrl+Shift+R` / `Cmd+R`), Outpost Desktop shows a compact floating status card and cleanly reattaches with a fresh launch token.

### Native ergonomics

- **Image paste**: Copy a screenshot and paste normally (`Ctrl+V` / `Cmd+V`). Outpost uploads the image to the remote machine and passes it to the coding agent (or choose **Paste image as file path** from the right-click menu).
- **Image paste quality** is in **Terminal settings** on Desktop and the terminal’s right-click menu on the web. **Auto** leaves images below 2 MiB alone, tries lossless compression for screenshots, and can compress large JPEGs on remote connections. **Optimized for bandwidth** also allows lossy compression on large screenshots. Both modes try to fit oversized still images under 16 MiB before reducing resolution. **Original** keeps the original quality and enforces the 16 MiB limit. Desktop converts clipboard TIFF and BMP images to PNG first. Use a regular file upload to keep the exact file or transfer an oversized animation.
- **Drop files**: Drag files from your file manager onto a local terminal to type their paths, as other terminals do: quoted for the shell where needed, separated by spaces, and followed by one. PowerShell, Command Prompt and WSL each get the form they read. On an Outpost session a menu asks whether to paste the paths on this computer or to **upload** the files to the session's machine and paste their paths there; it shows the total size. A small card in the pane's corner shows the upload's progress while you keep working, with a button to cancel it. Uploads take files up to 512 MiB each, and appear in the session's **Files**. The web terminal offers the same upload when you drop files on it, and **Attach the image** for a single image; browsers do not reveal where a dropped file is on your computer, so there is no local path to paste.
- **Inline images and file viewer**: Images that Kimi Code, Pi and omp show in their transcript (a pasted screenshot, an image a tool read) appear in the terminal, in Outpost Desktop and the web terminal alike, and come back when you reconnect. Click an image to open it full size in the built-in viewer, where Outpost Desktop supports zoom/pan, right-click actions, copy to clipboard (`Cmd+C` / `Ctrl+C`), animated GIF playback, and saving. Pi and omp show images in their regular mode, not fullscreen.
- **Newlines**: Press `Shift+Enter` to insert a literal newline in coding tools without submitting the prompt.
- **Clipboard (OSC 52)**: Copy inside remote tools (including `tmux` or editors) and it lands on your local clipboard.
- **Auto-open from CLI**: Running `outpost new` or `outpost attach` inside any Outpost Desktop pane (including a local WSL/SSH shell pane!) automatically opens and focuses the target session in a new tab. See [Machine CLI](05-machine-cli.md#auto-open-in-outpost).

![Opening an inline image in the native terminal viewer](../images/desktop-images.gif)

- **Session TODO (`Cmd+Shift+L` / `Ctrl+Shift+L`)**: Open a per-session scratchpad and pending-prompts drawer saved on your Outpost server. Tabs, split pane headers, and session lists display a lowkey count whenever prompts are waiting, and **Type In** pastes a queued prompt straight into the terminal input without auto-submitting.
- **Session Info (`Cmd+I` / `Ctrl+Shift+I`)**: Inspect a managed session's live status, machine, directory, tool/model/provider/context-window settings, start command, MCP servers, environment variables (masked by default), and conversation history in a slide-over drawer.
- **Pending messages**: When cross-agent or scheduled messages are waiting to be typed into a terminal session, the waiting banner lets you open **View pending** to inspect queued messages from most imminent to least, copy their text, or delete entries before delivery, or click **Deliver now** to send the next one immediately.

![Opening Session TODO in Outpost Desktop, adding a pending prompt, and typing a queued prompt straight into Claude Code](../images/desktop-todo.gif)

### Interactive SSH bridge

When you run interactive `ssh` from an **Outpost Desktop local shell** (PowerShell, Command Prompt, WSL, zsh, or bash) to a Linux machine that has the Outpost machine service installed, Outpost transparently upgrades that SSH session (connections to hosts without Outpost pass through unchanged).

Running `claude`, `codex`, `kimi`, `agy`, `pi`, `omp`, or `opencode` inside that SSH session automatically gains Outpost Desktop conveniences without creating a managed session first:

- **Image paste over SSH**: Paste screenshots with `Ctrl+V` / `Cmd+V` (or **Paste image as file path** from the right-click menu) directly into the remote agent.
- **Live status badges**: Tab and pane headers display live working, waiting, and turn-finished indicators via OSC 7501.
- **Outpost MCP**: On enrolled machines, Claude Code, Codex, Kimi Code, Antigravity CLI and OpenCode receive Outpost's built-in history search and machine/session read tools automatically.

> [!NOTE]
> To turn the SSH bridge off, set `OUTPOST_DISABLE_SSH_BRIDGE=1` in your shell environment.

### Keyboard shortcuts

| Action | macOS | Windows / Linux |
| --- | --- | --- |
| New local terminal tab | `Cmd+T` | `Ctrl+Shift+T` |
| Outpost sessions picker | `Cmd+Shift+O` | `Ctrl+Shift+O` |
| Switch session | `Cmd+P` | `Ctrl+Shift+P` |
| Split side by side (opens chooser) | `Cmd+D` | `Ctrl+Shift+D` |
| Split top and bottom (opens chooser) | `Cmd+Shift+D` | `Ctrl+Alt+D` |
| Focus another pane | `Cmd+Option+Arrow` | `Ctrl+Alt+Arrow` |
| Move back / forward one word in shells with Emacs bindings | `Option+B` / `Option+F` | `Alt+B` / `Alt+F` |
| Zoom or restore focused pane | `Cmd+Shift+Enter` | `Ctrl+Alt+Enter` |
| Find in terminal | `Cmd+F` | `Ctrl+Shift+F` |
| Session TODO | `Cmd+Shift+L` | `Ctrl+Shift+L` |
| Session Info | `Cmd+I` | `Ctrl+Shift+I` |
| Reload / reconnect terminal | `Cmd+R` | `Ctrl+Shift+R` |
| Close focused pane / tab | `Cmd+W` / `Cmd+Option+W` | `Ctrl+Shift+W` / `Ctrl+Alt+W` |

## Codex visualizations

When Codex includes an interactive chart in a new reply, open **Session files**
and select the file ending in `.viz.html`. On mobile, tap **Open visualization**.
The CLI can still display “Visualization unavailable on this device” in the
terminal. The saved chart works independently of that message.

Outpost saves a snapshot of each referenced HTML fragment up to 2 MiB from
the current Codex thread’s visualization folder or the project’s `work/` folder.
It stays with the other session files on the machine. The preview runs in a
sandboxed frame. Charts that use external libraries may need internet access.

## Web terminal

The Web terminal runs in desktop and mobile browsers (including as a standalone PWA):

![Outpost Web terminal toolbar with search, session files, bell alerts, image upload, on-screen keys, and message composer](../images/web-terminal.png)

- Supports session file browsing, image paste and upload, in-terminal search (`Ctrl+F` / `Cmd+F`), per-session TODO notes & pending prompts (`Ctrl+Shift+L` / `Cmd+Shift+L`), bell notifications, automatic reconnect, and **OSC 7770 auto-open** when you run `outpost new` or `outpost attach` inside a web terminal.

### Phones and tablets

Open your Outpost server from a phone or tablet browser (or add it to your Home Screen as a PWA) to check session status and jump into any terminal on the go:

![Outpost Machines view on a phone](../images/phone.png)

- Includes a swipeable mobile **KeyBar** (`Esc`, `Tab`, `Ctrl`, `Alt`, arrows, `⇧↩`, `^C`), a multiline message composer that stays above the on-screen keyboard, and a **Select text** mode for native copy handles.

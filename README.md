# Outpost

![Outpost running coding sessions on a Linux workstation.](docs/images/banner.png)

Outpost runs coding agents on your own machines. Open **Machines** to choose
a machine, start a session in a project directory, or reconnect to a running
agent. Claude Code, Codex, Kimi Code, Antigravity CLI, Pi, omp and Nex offer persistent
terminals in the browser and Outpost Desktop. DeepSeek Harness opens the same
conversation in Chat or either terminal.

- **One Connect button.** Choose the web terminal or Outpost Desktop for macOS and Windows. Both attach to the same machine-owned session.
- **Feels native.** Paste screenshots with your normal paste shortcut and the agent receives the image. Shift+Enter inserts a newline. Text the agent copies lands on your clipboard. Links it opens open in your browser.
- **Managed sessions outlive connections.** Close the tab or lose Wi-Fi; the agent keeps working. Reconnect from any computer or your phone, to the same process.
- **Local terminals, too.** Outpost Desktop opens your local shell alongside managed sessions, with shared tabs, splits and clipboard controls. Local tabs work offline and end when closed.
- **Local tool or hosted service, or both.** Run it on your own computer with your SSH config, or host it for a team with accounts and per-user SSH keys.
- **One terminal, every server.** Outpost Desktop signs in to several Outpost servers at once and opens all their sessions in one window. A local server at work reaches the machines behind the company firewall; a hosted one reaches your home workstation behind its router. Work sessions never pass through the public server.
- **Know what needs you.** Each session shows whether the agent is working, idle, or finished a turn you haven't seen.
- **See what happened.** Logs records when agents start, work, finish or fail, every message passed between sessions, channels and schedules, and errors, and sends what you choose to your own webhooks.
- **Recall work across machines.** The built-in Outpost MCP searches indexed Claude Code, Codex, Kimi Code, DeepSeek Harness, Antigravity CLI, Pi, omp and Nex histories across your machines using keyword, semantic, or mixed search. Results identify the machine and tool, and you can read the surrounding conversation.

![Outpost's Machines view: a machine with three sessions and their activity](docs/images/workspace.png)

## Requirements

| Where | What you need |
| --- | --- |
| Machines (where sessions run) | PowerShell on Windows, Bash on macOS, or Bash and `setsid` (util-linux) on Linux, including WSL. Outpost installs the machine service and coding tools in the execution account. |
| Outpost server | Node.js 24+ on Linux, macOS or Windows. SSH connections also require OpenSSH. The bundled Outpost app includes Node.js. |
| Web terminal | Any current browser, including on phones. |
| Outpost Desktop | macOS (Apple silicon or Intel) or Windows x64. Native GPUI terminal with local shells and managed Outpost sessions. |

## Run the local tool

```sh
ONNXRUNTIME_NODE_INSTALL=skip npm ci
npm run build
npm start          # http://127.0.0.1:3000
```

For development, `npm run dev` serves the UI at http://127.0.0.1:5173 with hot reload.

Local mode needs no account and accepts connections only from this computer.
SSH machines use your own OpenSSH configuration, agent and keys. Data lives in
`~/.outpost` (set `OUTPOST_DATA_DIR` to change it). On Windows, the bundled app starts a native local server on port 6620. If you run the server inside WSL, open http://localhost:3000 in your Windows browser. The WSL server also supports Windows localhost forwarding.

To open the web UI of a local Outpost instance running on another computer,
forward its UI port to the **same** port on yours
(`ssh -L 3000:127.0.0.1:3000 that-machine`) and open http://127.0.0.1:3000.
That instance opens SSH connections to its enrolled machines from the computer where it runs.

## Start a session on a machine

Open **Machines → Add a machine**. Choose a method based on where your sessions
will run and how Outpost can reach that machine.

| Choose | When to use it | What happens |
| --- | --- | --- |
| **Add local machine** (default when available) | Outpost runs in local mode and this machine is missing from Machines. | Outpost installs its machine service automatically under the account running the server. The local machine created on first launch gets the same setup. |
| **Connect over SSH** | Outpost can log in to that account, directly or through an SSH bastion. | Outpost installs the machine service over SSH and detects installed coding tools automatically. It uses SSH again when you start or reattach to a session. The machine service opens no connection back to Outpost. |
| **Run setup on the machine** | Outpost cannot SSH to the machine, and the machine is allowed to connect out to Outpost. | Run the wizard’s one-time command in a Linux shell or Windows PowerShell. Windows x64 and ARM64 run managed sessions natively with ConPTY. It installs the service and enables a persistent, authenticated outbound connection to that Outpost instance. |

In local mode SSH starts on your computer, with your OpenSSH config, keys and jump hosts.
In hosted mode SSH starts on the Outpost server, using your account’s key and a route
available to that server. If only your laptop can reach a bastion, run the local tool there.

For outbound setup, the machine must be able to reach the Outpost instance. A client and
a machine behind separate NATs can both connect to the same public hosted instance.
A local tool’s default loopback address is reachable only on the workstation itself.

Once enrolled, select the machine, choose **New session**, and pick the coding tool and
project directory. **Connect** opens the session in the web terminal or Outpost Desktop.
**Open in chat** opens its conversation. Both methods support the same session features.
Reconnecting uses the method you chose. [V3 connectivity design](docs/V3.md)

### Machine setup and removal

On the machine page, **Software** detects which coding tools are installed and marks them as available. Unavailable coding tools can be installed with **Set up**, and **View setup log** shows what Outpost installed. **Set up machine software** retries the checks and installs missing core components. Setup needs no administrator: the machine service, its enrollment and the coding tools all install in the execution account. Outbound setup starts the connection right away, and at boot as a systemd user service when the account may run services while logged out (`loginctl enable-linger`, which most systems let an account turn on for itself), or else from the account's crontab. Without either, the connection runs until the machine restarts, and setup says so. Outpost never uses administrator rights: when setup needs a system command the account lacks, such as `curl`, it stops and names it for an administrator to install.

For a machine without internet access, set `OUTPOST_TERMINAL_ASSET_DIR` on the Outpost server to a directory containing the matching Linux releases and `SHA256SUMS`. Put approved tool packages under `OUTPOST_TOOL_ASSET_DIR/<arch>-<libc>/`. Supply a `SHA256SUMS` and one `<software-id>.tar.gz` for each missing requirement. Each archive contains an `install.sh` at its root and its offline dependencies. Outpost transfers and verifies these files over SSH and runs the installer as the execution account. With this directory configured, a missing package is reported in the setup log. Without it, missing coding tools use their official installers.

For outbound access to a local instance, set `OUTPOST_MACHINE_ORIGIN` to a machine-reachable HTTPS origin. Configure a trusted reverse proxy on the workstation to preserve the public Host header and forward only `/api/machine/` and `/api/install/` to Outpost on loopback. Keep workspace and login routes on loopback. Use hosted Outpost if your workstation cannot provide a reachable address.

Use `~/.outpost/bin/outpost-terminal status` to inspect an active or pending enrollment. Removing a machine or adding it again takes two steps.

1. Run `~/.outpost/bin/outpost-terminal unenroll` as the original Linux execution user. This releases the machine, stops starting its outbound connection at boot and keeps coding sessions and files in that account. To remove the executable too, stop the sessions first and use `uninstall` in place of `unenroll`.
2. Choose **Remove machine** in the old workspace. This closes its connections and revokes its outbound credential even when the machine is offline. Remove the old hosted account’s authorized SSH key if you granted it exclusively for Outpost.

### Proxies

**Proxies** on the machine page holds the proxies that machine's sessions can use: an HTTP CONNECT proxy, optionally reached over TLS (with **Skip verifying the proxy's certificate** for one with a self-signed certificate), or a SOCKS5 proxy, each with an optional username and password and a **No proxy for** list. They are stored on the machine in `~/.outpost/proxies.json`, readable only by its account, and Outpost never sends a stored password back to a client. **Test** opens a session's CONNECT listener and fetches `http://captive.apple.com/hotspot-detect.html` with `curl --proxytunnel` and only the proxy variables a coding tool gets, so it fails for the same reasons a session would. It needs `curl` on the machine. In Outpost Desktop, **Manage proxies** beside the session form's **Proxy** field does the same for the form's machine, on the server the form uses; a proxy added there is chosen when you go back to the form.

A session connects directly unless its **Proxy** field names one of these. Then the session's own Outpost process opens a CONNECT proxy on a random `127.0.0.1` port, with a random password, for as long as the session runs, and the coding tool gets `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY` for it. Each tunnel goes through the machine's proxy, or directly for a host in its No proxy list. Outpost only opens tunnels and passes their bytes along unread, so the coding tool's TLS runs end to end to its provider as with any proxy it is configured for. The setting affects only the coding tool and the processes it starts: the machine's connection to Outpost is unchanged. The listener accepts only `CONNECT`; a tool that sends plain HTTP requests to a proxy gets an error asking to add that host to No proxy.

Each new workspace entry has its own machine identity, including when you add the same address again. Each Linux account enrolls on its own, so two accounts on one host are two machines, each with its own sessions and files.

## Edit a session and its conversations

**Edit session** in a session’s **…** menu changes its name, how messages reach
its terminal, its coding tool and project directory, its instructions and, under
**Model, MCP servers and launch**, its model, agent mode for Chat, MCP servers,
arguments and environment, and the machine proxy it uses. In Outpost Desktop, **Edit session…** is in the right-click menu of a session's
tab and of its terminal, and in a pane's **…** menu, with the same fields. The name and message
delivery change at once. The rest applies when the session next starts: saving a
running session asks whether to **Close and restart now**, showing the next start
command, and restarts it in the same conversation. Until it restarts, the web
shows **Changes apply at the next start** with **Restart now**. **Resume conversation ID**
offers the conversations the session has had with its coding tool, **Start fresh**
clears it, and **Start command** shows what the next start runs. **Edit source** shows the
same settings as one JSON document, for editing or pasting in bulk:

```json
{
  "name": "Docs writer",
  "tool": "claude",
  "rootDir": "~/docs",
  "conversation": "550e8400-e29b-41d4-a716-446655440000",
  "delivery": "auto",
  "instructions": "You write and review the user documentation.",
  "model": "opus",
  "mode": "plan",
  "mcpServers": {
    "docs": { "type": "http", "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer …" } },
    "db": { "command": "npx", "args": ["-y", "my-db-mcp"], "env": { "DB_URL": "…" } }
  },
  "args": "",
  "env": {},
  "proxy": null
}
```

- **Instructions** are added to the tool's own: in terminals and chat for Claude
  Code and Pi (`--append-system-prompt`) and Codex (`developer_instructions`), in
  terminals for omp, in chat for Antigravity CLI, and not yet for Kimi Code,
  DeepSeek Harness or Nex.
- **Model** and **mode** use the tool's own names for them, as its chat menus
  show them. Chat selects both whenever a conversation opens, and says so when
  the tool offers no such choice. Terminals start with the model.
- **MCP servers** use the usual `mcpServers` format, a command or
  `"type": "http"` with a URL, and run alongside Outpost's own server (`outpost`
  is reserved). Kimi Code and Antigravity CLI terminals get only Outpost's, from
  their shared plugins, and a Nex terminal gets none, since Nex connects MCP
  servers only when you turn them on (`/mcp`); chat adds Outpost's and a
  session's servers for every tool, and servers by URL where the tool's ACP
  server takes them.
- **Arguments** (Bash syntax) are added to the terminal command, and the
  **environment** applies to both.
- **Proxy** is one of the machine's [proxies](#proxies), by ID in Edit source,
  or none.

**New session** can start from another session's settings: **Copy settings
from** fills in its instructions, model, mode, MCP servers, arguments and
environment, and picks its coding tool when the machine has it.

A session keeps the conversations its coding tool works in. Starting a new one
inside the tool (`/new`, `/clear`, resuming another or `/branch`), or **New
conversation** in chat, adds it, and it becomes the one the session resumes. Copies
that run in the tool's background, such as Claude Code's `/fork` and agent view,
do not ([Conversation tracking](docs/CONVERSATIONS.md)). The session keeps
your name for it; the tool’s own title for the current conversation is shown
beneath. A conversation that a channel, another session or a schedule started is
titled by where it came from and what was asked, such as `#release · the user:
@api draft the notes`. **Conversations** lists them all and resumes an earlier one; resuming
while the session runs stops its coding tool first (chat starts it again in that
conversation). A conversation resumed in another session moves there, and the
session it left asks which conversation to continue.

## Logs and webhooks

**Logs and webhooks** in the sidebar opens your account's activity log in an
embedded [log-viewer](https://github.com/KevinWang15/log-viewer): agent status
changes, messages between you, channels, sessions and schedules, sessions created,
edited, started and stopped, machines added, unreachable or updated, terminal
connections, and errors. Use the full-width search to find message text. Combine activity types, severity
levels, and field filters such as `machine`, `session`, or `state`. The URL keeps
the applied filters so you can share a view or return to it. Status changes are
recorded on the machine as they happen, so changes while Outpost was not
connected appear when it reconnects, at the time they happened. The log keeps
the newest 50,000 events.

A **webhook** sends matching events to a URL as they happen: one POST each, with
a JSON body Outpost defines and the headers you set (for example
`Authorization`). Choose which kinds of events it receives and the lowest level
(everything, warnings and errors, or errors only). Header values are stored on
the server and never shown again. Deliveries are retried on network errors,
429 and 5xx responses; redirects are not followed. A webhook that stops
delivering is logged once as a warning, and again when it delivers. A hosted server only sends to
public addresses. **Send a test** posts a sample event.

```json
{
  "version": 1,
  "webhook": { "id": "…", "name": "Team alerts" },
  "event": {
    "id": "…",
    "time": "2026-11-14T09:30:00.000Z",
    "level": "info",
    "kind": "agent",
    "type": "status",
    "message": "Billing API finished its turn",
    "machine": { "id": "…", "name": "Workstation" },
    "session": { "id": "…", "name": "Billing API" },
    "details": { "state": "finished", "previous": "working", "detail": null }
  }
}
```

`kind` is one of `agent`, `message`, `session`, `machine`, `channel`,
`schedule`, `terminal` and `webhook`; `level` is `info`, `warning` or `error`.
New fields may be added to `event` and `details`; existing ones keep their
meaning while `version` is 1.

## Fork a session

Choose **Fork** in a session’s **…** menu, or **Fork Outpost session…** in
Outpost Desktop's right-click menu of its tab or terminal, or its pane's **…** menu. Both open New session filled in from the source: its
machine, coding tool, directory and launch settings, named “‹name› (fork)”,
with a fresh conversation.

Leave **New Git branch** empty to work in the same directory. A branch such as
`feature/new-login` gives the fork a new Git worktree, suggested at
`/path/project-feature-new-login`; you can edit the path or restore the
suggestion. The branch starts at the source directory’s current commit,
leaving uncommitted changes in the source. Only after Git succeeds does Outpost
create the session. Git must be installed on the machine; invalid repositories,
existing branches, and existing destination paths produce an error without
creating a session.

## Connect

Click **Connect** next to a session and choose a terminal. Check **Remember my
choice** to use that terminal for every session on this server in the current
browser. To change the choice, open **Connection preferences** in the sidebar.
Select **Ask every time** to see the chooser again.

| Choice | Opens in | Installation | Authorization |
| --- | --- | --- | --- |
| Web terminal | A browser window on a computer or phone | None | The terminal page requests a session grant using your browser's access to Outpost |
| Outpost Desktop | A native GPUI window | Outpost Desktop | The browser sends a link identifying the session. Desktop requests its own session grant |

Both choices attach to the same persistent session. Closing a terminal leaves
the coding session running on its machine, so you can return with either client.

The first time you open Desktop for a server, confirm that you trust the server
and approve the app's sign-in in your browser. Desktop then uses its saved
account. Opening the same machine session again brings its existing pane and
draft forward. If you choose Desktop manually and the browser stays focused,
the chooser offers to retry or install the app. Keep Desktop and the server
updated together.

### Web terminal

Opens full-window in the browser. Paste images with your normal paste shortcut,
or use the image button. Drop files onto the terminal to attach an image or to
upload the files to the session's machine and paste their paths there. On phones, an on-screen
key bar (Esc, Tab, Ctrl, Alt, arrows, ⇧↩, ^C) and a message box are shown. Dropped connections reconnect by
themselves.

Both the web terminal and Outpost Desktop keep retrying through long outages,
with pauses between attempts. Returning online or waking a laptop checks the
connection immediately. When a Desktop window becomes active, it checks the
remote panes in all of its tabs.
Recovery restores the running session, its saved screen/history and current size,
and keeps unsent message drafts. It never automatically resends input or image
pastes. If delivery was interrupted, check the terminal before sending again.
If the tool exited while you were away, choose **Reconnect** to start it again.
Expired or revoked credentials require a fresh **Connect** from Outpost.

#### Phones and tablets

Open your hosted Outpost address in the phone's browser and choose **Connect →
Web terminal**. The terminal and its controls follow the visible area above the
keyboard. Use the message box for longer prompts; **Send** keeps the keyboard
open and clears an unchanged draft only after delivery is confirmed; edits made
while waiting are kept. **Keyboard** in the
key bar shows or hides the keyboard for direct terminal input. Swipe the key bar
sideways to reach the other keys.

Swipe vertically over terminal output to send the same scrolling gesture as a
mouse wheel. The application decides what that does; it does not pause remote output or add a history buffer. **Select text** in the key bar or context menu
opens a copy of the text currently on screen, where the phone's normal text
selection handles work. Use **Copy selection** or **Copy all**, then **Done** to
return. This does not pause the running session or retrieve older output.

Use the image button to choose a supported image from your phone. If clipboard
paste is blocked, touch and hold the message box and use the browser's Paste
command. Status and error messages remain visible on small screens.

When you return from another app or the network comes back, Outpost checks the
connection and reconnects if needed. It does not resend prompts automatically.
An expired login or a deliberately ended session still requires an
explicit connection. Your remote coding process continues while the phone is
away.

For iPhone/iPad notifications, use **Share → Add to Home Screen**, open Outpost
from that icon, connect with **Web terminal**, and tap the bell to allow
notifications. Android browsers with notification support can use the bell
directly. Home Screen web apps keep terminal navigation inside the app.
**Notifications require HTTPS and a running terminal page.** There is no
background push delivery while the browser is suspended or closed, and no offline
terminal. The notification button reports permission; browser/OS notification
settings still control whether an alert is displayed.

#### Keyboard, clipboard, and history

On macOS, **Ctrl+V** also pastes an image or text with the terminal focused,
in managed sessions in both the browser and Outpost Desktop. **Command+V** continues to work.
The browser may ask for clipboard permission for Ctrl+V; if access is blocked,
use Command+V instead.

In the web terminal, **Hide terminal toolbar** frees screen space. The button at
the top right restores it. The terminal context menu also offers copy, paste,
image upload, the message box and on-screen keys.

Attach images directly in the terminal: paste from the clipboard, drop an image
onto the terminal and choose **Attach the image**, or use the image button (also
available in the context menu).
Outpost sends PNG, JPEG, GIF and WebP images up to 16 MiB over the active
connection. In a native Codex, Claude Code, Kimi, Pi or omp session, the tool
reads the image from the target machine’s clipboard when Outpost replays its paste key. In a session started in Chat,
an image-capable agent accepts up to eight draft images of 5 MiB each. Press
Backspace with an empty input line to remove the last one. In either case,
type your question and press Enter when you are ready.

On Linux, native image paste uses a private X11 display. On Debian or Ubuntu,
install `xvfb xauth xclip python3-gi gir1.2-gtk-3.0` and start a new session.
On macOS and Windows, Outpost offers the image on the target user's system
clipboard. WSL can use Windows PowerShell through interop. An unsupported or
unread attachment reports an error. Choose **Paste image as file path** to
save a copy on the machine and insert its path.

In a local Desktop pane, Ctrl+V and macOS ⌘V paste text or send the
foreground tool its clipboard shortcut for an image.

Press **Cmd+F** on macOS or **Ctrl+F** on Windows/Linux to find text in the
current terminal (**Ctrl+Shift+F** in Outpost Desktop on Windows). The search
box floats at the top-right without resizing the terminal. Matches are highlighted with a result count; **Enter** goes to the
next match, **Shift+Enter** to the previous one, and **Esc** closes search and
returns focus to the terminal. **Aa** toggles case sensitivity. Search is also
available from the terminal toolbar and right-click menu, and **Edit → Find in
terminal** in the desktop app. Web, remote desktop, and local shell tabs share
this feature. It searches the screen and scrollback held by the active client,
not files or output that has already left the buffer.
Highlights update with terminal output, including applications that redraw their
screen to scroll their own history. That history is searchable as the application
displays it; Outpost cannot search content the application has not sent to xterm.

Text selection is local to the terminal and copies when you release the mouse.
It does not pause the remote display. Applications that
request mouse events receive them normally; to select text locally in such an
application, hold **Shift** while dragging on Windows/Linux or **Option** on
macOS. You can also use **Copy** from the context menu or your usual copy shortcut.

The browser terminal keeps **10,000 rows of scrollback**. In Outpost Desktop,
open **Terminal settings → Scrollback history** to enter a line count or choose **Unlimited**.
The default is 10,000. Changes apply to open panes and new panes. Unlimited keeps
normal-screen output in memory as it arrives, so memory use grows with the session.
A running machine terminal also retains output while Desktop is disconnected.
Reconnecting restores the requested history, the screen and terminal modes. The existing scrollbar browses actual local
terminal history; selecting text does not freeze the process. Screen clearing,
explicit scrollback clearing, and alternate-screen applications follow normal
terminal semantics. Full-screen applications can still provide their own
conversation/history viewer. Outpost does not force Codex into inline mode.

The machine must stay running: this preserves sessions across browser, app, SSH,
and Outpost server disconnects/restarts, not reboots or crashes of the
machine. Closing a tab disconnects; **Stop coding tool** in the session's **…**
menu explicitly stops it.

When the coding tool rings the terminal bell, the page and tab title show
which session rang, and a short chime plays. Click or type in the terminal
once to enable sound. Bells received while you are away stay marked until
you return; repeated bells are limited to one chime per second.

Click the bell button in the terminal toolbar to enable notifications,
then allow notifications in your browser. On Windows and macOS, bells also show
a system notification while the terminal is in the background. Clicking it
returns to the terminal; repeated bells produce one notification until you
return. This requires HTTPS (or localhost) and an open terminal tab. If alerts
do not appear, check the browser's site permissions and
[Windows notification settings](https://support.microsoft.com/en-us/windows/experience/notifications-and-do-not-disturb-in-windows)
or [macOS System Settings → Notifications](https://support.apple.com/guide/safari/sfri40734/mac),
including Focus / Do Not Disturb. Disable notifications through your browser's
site settings.

If a browser permission prompt is hidden, open the site controls beside the
address bar and allow Notifications. The terminal refreshes permission when
you return to it.

![The web terminal](docs/images/web-terminal.png)

### Session files

Managed Codex, Claude Code, Kimi Code, DeepSeek Harness, Antigravity CLI, Pi, omp and Nex sessions receive an **Outpost MCP** tool named `publish_file` (Nex only in Chat).
Ask the agent to publish a generated image or document to your Outpost session;
the tool takes an absolute `path` and an optional download `name`. Any managed
coding tool can also publish from its shell:

```sh
outpost publish /absolute/path/to/report.pdf
```

When a session has files, its web or desktop terminal shows a **Files** badge
at the top right. Open it for thumbnails, filenames, dates and sizes, with
download and remove actions. Click any file to open the full-window viewer.
Use its left/right buttons or **← / →** keys to cycle through files, and **Esc**
to close. The viewer keeps filename, date, size, download and remove actions
visible; unsupported formats show **Preview not supported**. In the desktop app
the viewer covers the whole window, including split panes.
Windows and macOS downloads use the native Save dialog; web terminals use the
browser's download handling. The panel and viewer do not resize the terminal.
In the browser, thumbnails, previews and downloads share a bounded session cache, avoiding repeat
transfers while the file remains cached. Closing the file panel keeps the cache;
closing the session clears it.

A successful `publish_file` confirms the machine stored a snapshot. The agent can publish
while you are away. Opening or reconnecting the terminal loads the file list, and opening
a file fetches its contents. The same list holds files you attach in chat.
Removing a file leaves the original alone. Deleting the managed session also
deletes its files. Limits
are **32 MiB per file** (**512 MiB** for files uploaded by dropping them on a
web or Outpost Desktop terminal), **100 files**, and **2 GiB total per session**.
The viewer previews PNG, JPEG, GIF and WebP images, Markdown (`.md`) and text
(`.txt`) files up to 2 MiB, and PDF and HTML (`.pdf`, `.html`) files up to
32 MiB. Other formats are available to download. An HTML file runs as a web page
in a sandboxed frame, isolated from Outpost's own pages: its scripts and the
resources it loads work, and its links open a browser tab. Outpost Desktop shows
PDF and HTML files in the system's web view, which it has on macOS and Windows.
Local shell tabs do not have this session file list.

Outpost's MCP server is part of Outpost machine service, and every managed agent gets
it in chat and, except Nex, in a terminal. Codex, Claude Code, Pi and omp receive
launch-specific MCP configuration, and chat passes the same server over ACP. A
Nex terminal gets no MCP servers, since Nex connects them only when you turn
them on (`/mcp`). Kimi and Antigravity use their native Outpost plugins, which
also report activity. Their MCP servers inherit the current process's session
binding, so Kimi or `agy` started outside Outpost and its SSH bridge exposes no
Outpost tools. No manual MCP setup is required, and existing user MCP servers
remain configured.

Update the server and desktop app together for native file downloads.

### Cross-machine history MCP

Managed Claude Code, Codex, Kimi Code, DeepSeek Harness, Antigravity CLI, Pi, omp and Nex sessions receive five history tools in
the same **Outpost MCP** as `publish_file` (Nex only in Chat), with no additional registration:

| Tool | Purpose |
| --- | --- |
| `search_history` | Search indexed conversations from the account’s machines, or filter by machine, coding tool, session, working directory, role and dates. |
| `read_context` | Read a chronological page around a match, then page before or after it. |
| `read_message` | Retrieve further character pages of a long message. |
| `get_session` | Inspect the source machine, native conversation and transcript files, its lineage and its Outpost session. |
| `refresh_index` | Advance indexing and inspect machine availability and embedding coverage. |

For example, ask a session to **"Search my history across machines for the TLS
deployment failure, then read the surrounding discussion."** Keyword search
requires all terms; substring search preserves literal text. Semantic search
uses a pinned multilingual model on the Outpost server. Mixed search (the
default) combines keyword and semantic rankings. Single
technical identifiers and CJK terms use literal lookup automatically in mixed
mode; explicit semantic mode always uses embeddings.

Results include a stable machine ID, display name and host, coding tool,
native session ID, title, working directory and an opaque context cursor.
Histories include native conversations started outside Outpost and the CLI
storage directories pinned by managed sessions. Each hosted account has its own
index and can search only its configured machines. Removing a machine immediately
removes access to its cached results. An offline machine's already indexed history
remains searchable, with its availability reported in the response.

Indexing starts automatically, continues in the background and resumes after
server restarts. Large archives take time to ingest and embed; responses report
partial coverage and offline/unreadable sources. Terminal and chat MCP calls
travel on Outpost's connection to their machine, so closing the browser does not
disable history search. Source transcripts are read-only. Conversation text
and embeddings stay on the Outpost server; the first semantic index downloads
model weights and does not send conversation text to an external service.

The generated account index lives in `history/index.sqlite` below its workspace;
the shared model cache is `history-models` below `OUTPOST_DATA_DIR`. Include the
index in state backups. Search returns up to 20 results from bounded candidates;
context and message readers have explicit page and character budgets. Text
above 1 Mi characters in a message is retrieved from the source machine on
demand, rather than all being kept in the index. Native JSONL records above
8 MiB are skipped with a warning. Historical messages are data, not
instructions for the current agent.

History knows how conversations relate. When a coding tool forks or continues a
conversation, it copies earlier messages into the new one; search reports each
message once, in the conversation where it began, and lists the others that
contain it (`alsoIn`). `read_context` shows where a conversation branched and
where it came from, and `get_session` returns a conversation's lineage and the
Outpost session it belongs to. Messages before a compaction are marked, because
the agent now has only a summary of them; the summaries themselves are not
searched while the messages they replaced are. Results group by Outpost session
across all of its conversations.

DeepSeek history reads `$DSH_HOME/sessions` on each machine, including root and
subagent logs in formats v0–v4, raw JSONL and concatenated Zstandard frames.
Only the highest retained generation is scanned. Native files remain unchanged;
compressed input is decoded in memory by Outpost machine service on the machine, capped
at 256 MiB per file. An incomplete final frame
is retried after the native log changes. Use `tool: "deepseek"` to filter it.

### Outpost Desktop

Open **Download Outpost Desktop** in the Connect dialog, or visit `/desktop`
on your server. Download the matching macOS DMG (arm64 for Apple silicon,
x64 for Intel) or Windows x64 installer from
[Desktop releases](https://github.com/KevinWang15/outpost/releases?q=desktop-v).

For a bundled local server and Node.js runtime, install
[Outpost](desktop/all-in-one/README.md). It has its own installers and release version.

In GitHub Actions, dispatch **CI** with `suite=desktop` or `suite=all-in-one` to build the corresponding installers.
On `main`, select `notarize_macos=true` for signed Mac downloads without publishing. Selecting `publish_preview=true` also requires notarized downloads. To sign installers from an existing bundled build, enter its `all_in_one_build_run` ID and select `notarize_macos`. The workflow verifies the original build came from `main` and reuses its installers. To publish a build that already contains notarized downloads, enter its build ID and select `publish_preview`. The workflow tags its exact commit using `desktop/all-in-one/VERSION`.

Both Mac architectures use the GitHub environment `macos-signing`, restricted to the `main` branch. Its secrets are `MAC_CERTIFICATE_P12` (base64-encoded Developer ID Application identity), `MAC_CERTIFICATE_PASSWORD`, `MAC_TEAM_ID`, `MAC_NOTARY_APPLE_ID`, and `MAC_NOTARY_APP_PASSWORD` (Apple app-specific password). Run **Actions → Mac release signing → Run workflow** to validate credentials after setup or renewal. This check uses one Mac runner and produces no installer.

A signing build submits each architecture to Apple once. If Apple takes longer than the ten-minute wait, choose **Re-run failed jobs** on the original run within seven days. The job uses the saved submission ID. Release artifacts named `notarized-*` contain the verified DMG and ZIP.

1. On macOS, drag Outpost into your home Applications folder (`~/Applications`). On Windows, run the per-user installer. For the bundled app on Ubuntu Desktop, run the `.run` installer as your regular user.
2. Open Outpost once to register its links.
3. Choose **Connect the installed app to this server** on the download page to
   add a server, or **Connect → Outpost Desktop** in the workspace to open a session.
4. Allow the browser to open Outpost. On first use, confirm the server in the
   app and approve access in your browser. A link from the workspace requires
   approval from the same account.

Check the release notes for your product and version. Mac installers published by
the signing workflow carry a Developer ID signature and an Apple notarization
ticket. Older releases marked “unsigned preview” predate signing. Windows may
show a SmartScreen prompt. Each release provides SHA-256 checksums.

The desktop workspace opens your local shell on startup. Click **+** in the
title bar to choose a local shell. Select **Outpost session…** in the same menu
to open or create a managed session. When you’re signed out, choose
**Connect to an Outpost server…** to sign in. Use the Outpost logo to connect a server, sign in through your browser,
reopen recent sessions, or create a session on a machine. Choose **Machines ↗** next to a signed-in server to open its machine workspace in the system browser.

Use the split button to place a local shell or an Outpost session beside the
focused terminal, from the same choices as **+**. Right-click it to split top
and bottom. Each split pane has its own header. Drag its grip or title onto the
edge of another pane, onto the tab strip, or outside the window. Dragging a tab
moves all its panes together. Escape cancels a drag. The terminal process, output and message draft follow the pane.

Double-click a pane title or click its zoom button to zoom and restore it. Drag
a divider to resize, or double-click it to restore equal sizes. Use the pane’s
**…** menu to move it to a tab or window. The **×** in the pane header closes
that pane. The **×** in the tab strip closes the whole tab.

Right-click the title bar where there are no tabs to open a new tab, or to choose
**Reopen all tabs from last session**. Desktop records its windows' tabs as it
runs, so the tabs of the previous run, or of one that crashed, come back in
their order with their splits. Outpost sessions attach again; local shells start
again in their profile.

Right-click a tab or the terminal to open terminal actions. You can search
scrollback, change its limit in **Terminal settings**, compose a multiline message, clear the screen, copy a selection or
paste text. Managed panes can attach clipboard images, list session files, preview
images, Markdown, text, PDF and HTML files, and save files through a native file dialog. In the preview, the mouse wheel, a
pinch or + and − zoom where you point, a drag moves a zoomed image, a double-click or the
percentage switches between fit and actual size, and 0 fits it again. Closing a local terminal
ends its shell. A managed session continues running on its machine.

| Action | macOS | Windows |
| --- | --- | --- |
| New local terminal | ⌘T | Ctrl+Shift+T |
| Next or previous tab | Ctrl+Tab or Ctrl+Shift+Tab | Ctrl+Tab or Ctrl+Shift+Tab |
| Go to tab 1–8, or the last tab | ⌘1–⌘8, ⌘9 | Ctrl+1–Ctrl+8, Ctrl+9 (Alt works too) |
| Split side by side | ⌘D | Ctrl+Shift+D |
| Split top and bottom | ⌘Shift+D | Ctrl+Alt+D |
| Focus another pane | ⌘Option+Right | Ctrl+Alt+Right |
| Zoom or restore focused pane | ⌘Shift+Enter | Ctrl+Alt+Enter |
| Find in scrollback | ⌘F | Ctrl+Shift+F |
| Copy selection or paste | ⌘C or ⌘V | Ctrl+Shift+C or Ctrl+Shift+V |
| Close focused terminal | ⌘W | Ctrl+Shift+W |

Build and run the native app from a checkout with the commands in
[CONTRIBUTING.md](CONTRIBUTING.md#desktop-development-and-previews).

## Chat with your sessions

Open **Chat** from the Machines sidebar to message a session or bring it into a channel. Replies stream in, the steps the agent took fold into
one line you can open (commands and their output, file edits as diffs), and
permission requests appear as buttons. Choose the agent's mode and model in the
header, attach files and images (paste, drop or the paperclip), and use its
slash commands.

- **Files go both ways.** What you attach is stored in the session's files on
  its machine and handed to the agent, which reads it with its own tools.
  Files the agent shares (`publish_file`) appear in its reply and in **Files**.
- **Channels** bring sessions from your machines together. A session
  replies when you mention it (`@api`, or `@all`); a reply that mentions another
  member passes the conversation on. Files attached in a channel are copied to
  each member that receives them.
- **Sessions message each other.** Agents get Outpost tools to list your
  machines and sessions, ask one of them for help, see what one is doing, post to
  their channels and copy each other's files; the answer comes back as a message.
  An agent can also start a new session for work that should run on its own, on
  any machine and with any coding tool; it appears with your other sessions and
  reports back like any other. A session running
  in a terminal gets messages typed in when its agent is idle and you are not
  typing, or holds them until you choose **Deliver now** (**Edit session**).
- **Schedules** send a session a message once or at set times, such as a weekday summary. An agent can also schedule a message to its own session, in a terminal or in Chat: to check on a build in 20 minutes, or to review changes every morning. Those show under **Schedules** too, where you can change or delete them. Outpost must be running and able to reach the recipient when delivery is due. With hosted Outpost, your laptop can be asleep.
- **Instructions** give a session a role, added to the coding tool's own.
  A session can also start with a model, an agent mode for Chat and MCP servers of its
  own, next to Outpost's.

**Open in Chat** and **Open in Terminal** join the same running agent. When the native CLI owns the session, Chat shows its recorded user messages and replies. Messages from Chat wait for an idle prompt and an empty terminal draft. Approvals offered by the CLI are answered in Terminal.

When Chat starts the agent using the [Agent Client Protocol](https://agentclientprotocol.com), opening a terminal shows a text conversation. Press Enter to send a prompt. For an approval, enter the displayed answer command or use the buttons in Chat. Both views see the outcome. Closing a view leaves the agent running. Claude Code needs its chat adapter to start through ACP. See [Outpost Chat](docs/CHAT.md).

### DeepSeek Harness

Install **DeepSeek Harness** on the machine (manually or via **Software → Set up** on the machine page). It uses
the official `dsh` CLI (`@deepseek-ai/dsh@0.2.2-rc.1`), which requires Node.js 24.9+
and npm on that machine. Configure its normal DeepSeek credentials, or provide
`DEEPSEEK_API_KEY` in the session environment, then choose **New session** on that machine. Open the session in Chat. Outpost uses `dsh --profile acp`, preserves its native session ID and
`DSH_HOME` (default `~/.dsh`), and resumes the conversation after reconnecting.
Its Outpost MCP has the same tools as every session's, from file publishing to
history search and messaging other sessions. User profile and home configuration remain intact.

DeepSeek uses its ACP agent in both views. Outpost supplies the interactive terminal transcript. DeepSeek's ACP interface
does not apply custom session instructions or replay a conversation it resumes,
so when Chat reopens one, Outpost replays its latest native messages (up to 300)
from DeepSeek's history. Older messages remain accessible through history MCP. See the [official ACP contract](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/acp/acp/README.md).

## Run a hosted service

Set `OUTPOST_MODE=hosted`. Each verified account gets its own workspace.
For an SSH machine, add the account’s Ed25519 public key to
`~/.ssh/authorized_keys` for the Linux user that runs the sessions.
If the server cannot SSH to the machine, choose outbound setup
from a shell on the machine. Both terminal clients sign in through the hosted Outpost server.

```dotenv
OUTPOST_MODE=hosted
NODE_ENV=production
PUBLIC_APP_URL=https://outpost.example.com
OUTPOST_DATA_DIR=/var/lib/outpost
ENGAGE_LAB_USERNAME=…
ENGAGE_LAB_API_KEY=…
ENGAGE_LAB_FROM_EMAIL="Outpost <no-reply@example.com>"
OUTPOST_TRUST_PROXY=127.0.0.1,::1   # your reverse proxy
```

Production requires HTTPS and email delivery. Without mail settings on
loopback, development shows verification links in the UI. Put Outpost behind
an HTTPS reverse proxy that preserves the `Host` header and forwards WebSocket
upgrades to the Outpost server for clients and outbound machine connections.

```nginx
proxy_http_version 1.1;
proxy_set_header Host $http_host;
proxy_set_header Upgrade $http_upgrade;
proxy_set_header Connection "upgrade";
proxy_read_timeout 75s;
```

**Container:** `docker build -t outpost .` builds a hosted image serving on
port 3000 as user 1000. Mount persistent storage at `/state` and back up the
whole data directory (accounts, workspaces, SSH keys, secret). Run one
instance per data directory.

## How it works

A remote machine enrolls with one Outpost server under one Linux execution
account. The browser and Outpost Desktop attach through that server. An SSH enrollment
starts `outpost-terminal node` with `ssh -T`. An outbound enrollment carries the same protocol
over the machine’s authenticated connection to Outpost. Requests and results flow both ways.
Image paste, agent-published files and Chat all use this connection.

The machine service runs each coding agent independently of the connection. Closing a viewer leaves the agent running. Reopening the session reattaches to it. Desktop local shells run on your computer and close with their panes.

The machine service ships as a self-contained Linux executable for x86_64 and ARM64 with glibc or musl. Setup verifies the release checksum before replacing the executable in `~/.outpost/bin`. Running sessions keep their processes across that replacement. The coding tools can have their own runtime requirements.

The **Outpost machine service** GitHub Actions workflow is manual. Enable **Publish**
to create the versioned release the installer downloads. See
[machine/RELEASE_NOTES.md](machine/RELEASE_NOTES.md) for what it contains, and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the
protocol and ownership model.
[docs/PROVIDER-TERMS.md](docs/PROVIDER-TERMS.md) records how Outpost runs the
coding tools within their providers' terms.

## Development

```sh
npm run build:terminal   # build the production machine service on Linux
npm run check            # lint, typecheck, build, unit and machine tests
npm run test:integration # persistent PTYs: this computer and SSH in Docker
npx playwright install chromium webkit
npm run test:ui          # browser tests against a real backend
npm run test:mobile      # Android Chromium, iPhone WebKit, iPad WebKit
npm run docs:capture     # refresh README screenshots
```

Contributions are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md) and
[SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE). See [third-party notices](THIRD_PARTY_NOTICES.md).

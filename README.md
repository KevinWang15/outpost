# Outpost

Run Codex, Claude Code, Kimi Code, and other coding agents on your own machines. Outpost gives each agent a persistent session in a project directory. Close your laptop while a job runs on your workstation, then reconnect to the same terminal from your desk or phone.

**[Download Outpost](https://github.com/KevinWang15/outpost/releases/latest)** · [Tour the native terminal](#work-in-the-native-terminal) · [Read the user guide](docs/guide/01-overview.md)

One native window can hold a Claude Code session on a work server and a Codex session on a home workstation. Here the session picker searches both servers and jumps to the matching pane.

![Outpost Desktop showing recent sessions from two servers, searching for Payments, and opening the matching terminal beside the other server's session](docs/images/desktop-servers.gif)

## Start on this computer

1. **Install Outpost.** On the [downloads page](https://github.com/KevinWang15/outpost/releases/latest), choose the **Outpost** DMG for your Mac, the EXE for Windows, or the user-installable `.run` for Ubuntu Desktop. The app includes Node.js and starts its local server at **http://127.0.0.1:6620**. It keeps running after you close the window.
2. **Add your machine.** Open that address and select **This computer**. If it’s missing, choose **Add a machine → Add local machine**. Outpost sets up the machine service under your account. Under **Software**, check that your preferred coding tool is available, or choose **Set up** and sign in to the tool as usual.
3. **Open your first terminal.** On the machine page, choose **New session**, name it, and select the tool and project directory. Choose **Connect → Outpost Desktop** and approve the connection in your browser when prompted.

Already have a server? The **Outpost Desktop** downloads for macOS and Windows include just the terminal. Open the Outpost logo menu, enter your server address under **Add a server**, and choose **Sign in with browser**.

## Work in the native terminal

### Keep local shells and agents side by side

Use **+** to open your local shell or an Outpost session. Use **Split** to put a second pane beside it. For example, keep a local shell open for Git while a remote agent runs tests. Drag a pane header to rearrange the workspace. The activity badge on a background tab tells you when an agent finishes a turn.

Press **⌘⇧O** on macOS or **Ctrl+Shift+O** on Windows and Linux to find a session or create one directly in Desktop. Each result names its machine and server. Your local server can reach hosts through your work VPN while a hosted server connects to your home machine. Desktop signs in to each independently.

### Find a detail in terminal output

Press **⌘F** on macOS or **Ctrl+Shift+F** on Windows and Linux. Matches light up as you type, including lines that have scrolled away. Press **Enter** to move to the next match. Here the search follows “ledger” through a migration run while the other pane stays visible.

![Desktop highlighting ledger in terminal output and stepping to the next occurrence](docs/images/desktop-find.gif)

### Give an agent a screenshot or a file

Copy a screenshot and paste it into a managed pane with **⌘V** or **Ctrl+V**. Outpost delivers the image to the coding tool on the session’s machine. When the tool displays an inline image, click it to inspect it at full size. To send a file from your computer, drop it on the pane and choose **Upload**. The agent receives a path it can open on its own machine.

![An image appearing inside a managed native terminal and opening in Outpost's image viewer](docs/images/desktop-images.gif)

Managed sessions keep running on their machine when you close a pane. A regular local shell ends when you close its pane. To bring back a previous layout, right-click the title bar and choose **Reopen all tabs from last session**. [Desktop controls and shortcuts](docs/guide/04-terminals.md)

## Connect the machines where you work

| Where the code lives | How to add it |
| --- | --- |
| The computer running your local Outpost server | Choose **Add local machine**. Outpost runs the service as your current user. |
| A machine reachable over SSH | Choose **Connect over SSH**. A local server can use your existing SSH keys, aliases, and jump hosts. |
| A machine behind a router or firewall | Choose **Run setup on the machine** and run the one-time command there. The machine connects out to your server. |

![Adding This computer in local mode and watching its machine software become ready](docs/images/local-machine.gif)

## Start a session and pick it up elsewhere

Give each task a name, a project directory, and a coding tool. You can come back to that session, start a fresh conversation, or fork it into its own Git worktree to try a different approach. From a shell on an enrolled machine, `outpost new` starts the same workflow in your current directory. [Sessions and conversations](docs/guide/03-sessions.md) · [Machine CLI](docs/guide/05-machine-cli.md)

![Creating a Codex session named Release notes in the Atlas project and seeing it in the machine's session list](docs/images/new-session.gif)

Away from Desktop, open a server you can reach in your browser and choose **Connect → Web terminal**. On a phone, the terminal has on-screen Esc, Tab, Ctrl, and arrow keys. Reconnecting brings back the running process and its scrollback.

## Coordinate agents in Chat

Create a channel for a project, add sessions from one or more machines on the same server, and use an **@mention** to ask a particular agent to respond. A builder and a reviewer can work in separate sessions while you follow the conversation in one place.

![Creating a release-room channel, adding Builder and Reviewer, and choosing the reviewer with an @mention](docs/images/channel.gif)

Attach a checklist or screenshot to a message so everyone in the channel has the same reference. Click the attachment to read it in Outpost. Agents can also publish files to their own session, search past conversations through Outpost’s built-in MCP tools, and schedule a follow-up. [Chat, schedules, and history](docs/guide/06-chat-and-logs.md)

![Sharing a Markdown release checklist in the channel and opening the formatted document](docs/images/shared-files.gif)

## Follow activity across machines

Open **Logs and webhooks** to see machines joining, sessions starting, and agents finishing a turn. Narrow the feed by activity type, message text, or a field such as the machine ID. The URL remembers the filters, so you can bookmark the view. Use a webhook to send selected events to your own service.

![Filtering the activity feed to machine events and searching for Workstation](docs/images/activity.gif)

## Run or contribute to Outpost

[Run a local server from source or host one for a team](docs/HOSTING.md) · [Development setup](CONTRIBUTING.md) · [Record the demos](scripts/readme-demo/README.md) · [Architecture](docs/ARCHITECTURE.md) · [Security](SECURITY.md)

[MIT license](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md)

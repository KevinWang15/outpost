![Outpost, the batteries-included manager for terminal AI agents](docs/images/banner.png)

Outpost is a batteries-included manager for terminal AI agents like Claude Code, Codex, and Kimi Code. Run agents on your own machines, give them a shared chat, and schedule follow-ups. When a task comes up again, an agent can search past conversations across tools and machines to find how it was solved. Sessions keep running when you close your laptop. Reconnect from Outpost Desktop or any browser.

**[Get Outpost](docs/GET-OUTPOST.md)** · [Get started](#get-started) · [Read the user guide](docs/guide/01-overview.md)

https://github.com/user-attachments/assets/3d32dd16-0701-4405-9a8c-8ebb390f1d8a

![Outpost Desktop with agents on three machines. Claude Code on build-01 finishes its migration and waits for review, Kimi Code on gpu-02 finishes in a background tab, and that tab opens on its answer.](docs/images/desktop-agents.gif)

- **Agents keep running.** A session belongs to its machine, not to your terminal. Close or restart your laptop, then reattach to the same process and scrollback from Desktop or a browser.
- **Every agent in one window.** Outpost Desktop is a native terminal for macOS, Windows, and Ubuntu Desktop. Remote agents and local shells share its tabs and split panes, and each tab shows whether its agent is working or needs you.
- **Search every agent's history.** Agents search past conversations from every coding tool on every machine, by keyword or by meaning, and read how an earlier session solved the same problem.
- **Files in both directions.** Drop files on a session to upload them to its machine, and let agents send you screenshots and documents back. You don't need a file server or `scp`.
- **The coding tools you already use.** Claude Code, Codex, Kimi Code, DeepSeek Harness, Antigravity CLI, Pi, omp, and Nex run in their own terminal interfaces, signed in to your own accounts.
- **The machines where your code lives.** Add this computer or a host you reach over SSH, or run a one-time setup command on the machine itself.
- **Agents that work together.** Put sessions from several machines in a Chat channel and @mention the one that should answer. Agents can also message other sessions and schedule follow-ups with Outpost's built-in tools.
- **Your servers, your data.** The app runs an Outpost server on your computer, and you can run one for your team. Each server keeps its own machines and history.

## Get started

1. **Install Outpost.** On the [downloads page](https://github.com/KevinWang15/outpost/releases/latest), choose the all-in-one **Outpost** DMG for your Mac, the EXE for Windows, or the user-installable `.run` for Ubuntu Desktop. The app starts its local server at **http://127.0.0.1:6620** and keeps it running after you close the window. [Which download do I need?](docs/GET-OUTPOST.md)
2. **Add your machine.** Open that address and select **This computer**. If it's missing, choose **Add a machine → Add local machine**. Outpost sets up the machine service under your account. Under **Software**, check that your coding tool is available, or choose **Set up** and sign in to the tool as usual.
3. **Start your first session.** On the machine page, choose **New session**, name it, and select the tool and project directory. Choose **Connect → Outpost Desktop** and approve the connection in your browser when prompted.

The server's **Getting started** page walks through the same steps. Already have a server? The **Outpost Desktop** downloads for macOS and Windows include just the terminal. Open the Outpost logo menu, enter your server address under **Add a server**, and choose **Sign in with browser**. To share a server with your team, you can [host one](docs/GET-OUTPOST.md#host-a-server-for-your-team).

## Keep every agent in view

In Outpost Desktop, open sessions from any machine as tabs, and split a tab to watch two agents side by side. A local shell can sit next to them, for example to run Git while a remote agent runs tests. Drag a pane header to rearrange the window.

Each tab and pane header shows its agent's state. A spinner means the agent is working. A bell means it finished a turn or is waiting for an answer, even when its tab is in the background. Press **⌘⇧O** on macOS or **Ctrl+Shift+O** on Windows and Linux to search every session on every server you're signed in to, or to start a new one.

### Drop files on a remote agent

Drag files from your computer onto an Outpost session. Outpost uploads them to the session's machine and pastes their paths there into the agent's prompt, so the agent can open them like its own files. A card in the corner shows the upload's progress while you keep working. Choose **Paste the paths on this computer** instead when you only want the local paths typed.

![Dropping a CI log and a trace on a Claude Code session on build-01, uploading both, and the agent reading them to find why the test fails](docs/images/desktop-upload.gif)

### Paste a screenshot into a remote agent

Copy a screenshot and paste it into an Outpost session with **⌘V** or **Ctrl+V**. Outpost delivers the image to the coding tool on the session's machine. When the tool shows the image in its transcript, click it to see it at full size.

![Kimi Code showing a pasted screenshot of the Machines page inline, then opening it in Outpost's image viewer](docs/images/desktop-images.gif)

### Keep notes and queue prompts per session

Press **⌘⇧L** on macOS or **Ctrl+Shift+L** on Windows and Linux (or choose **Session TODO…** from the menu) to open a session's scratchpad and pending-prompts list, saved on your Outpost server. Tabs and session lists show a subtle count whenever prompts are waiting, and **Type In** pastes a queued prompt straight into the terminal whenever you're ready.

![Opening Session TODO in Outpost Desktop, adding a pending prompt, typing a queued prompt straight into Claude Code, and watching the tests pass](docs/images/desktop-todo.gif)

Closing a pane leaves its session running on the machine. To bring back a previous layout, right-click the title bar and choose **Reopen all tabs from last session**. [Desktop controls and shortcuts](docs/guide/04-terminals.md)

## Search every agent's history

Outpost indexes the conversations of every coding tool on every machine you add, including the ones you started outside Outpost. Your agents search that index with Outpost's built-in MCP tools, by exact words or by meaning. Then they read the messages around a match. Ask Claude Code how you fixed a problem last month, and it can find the answer in a Codex conversation on another machine.

![Claude Code on build-01 searching past conversations for how a flaky ledger test was fixed, finding a Codex conversation on gpu-02, and applying the same fix](docs/images/desktop-history.gif)

The search by meaning uses a multilingual embedding model that runs on your Outpost server, so your conversations aren't sent to an outside service. Each server keeps its own index, private to your account, and reads the original transcripts without changing them. [Cross-machine history](docs/guide/06-chat-and-logs.md#cross-machine-history-recall-outpost-mcp)

## Get files from your agents

An agent can send you files from its machine with Outpost's `publish_file` tool, several in one turn if you ask. Ask for screenshots of a redesign before you let it commit, or for the `PROPOSAL.md` it just wrote. They arrive in the session's files, so you don't need to set up a file server, a shared folder, or `scp`. Outpost Desktop shows images and Markdown in its viewer, and the web terminal and Chat list the same files. Files sent while you were away are waiting when you reconnect.

![Claude Code publishing two screenshots and PROPOSAL.md, then the session files panel listing them, a screenshot in the viewer, and the rendered proposal](docs/images/desktop-files.gif)

Inside a session, the agent's shell and the scripts it runs can send a file with `outpost publish FILE` as well.

## Manage machines and sessions in the web app

Your Outpost server also serves a web app at its own address. For the server that comes with the app, that's **http://127.0.0.1:6620**. Its **Machines** page lists each machine with its coding tools and sessions, and shows what each agent is doing. You add machines and create sessions there. The sidebar opens **Chat**, **Logs and webhooks**, and the **Getting started** guide.

### Add the machines where your code lives

| Where the code lives | How to add it |
| --- | --- |
| The computer running your Outpost server | Choose **Add local machine**. Outpost runs the service as your current user. |
| A machine reachable over SSH | Choose **Connect over SSH**. A local server uses your existing SSH keys, aliases, and jump hosts. |
| Any other machine | Choose **Run setup on the machine** and run the one-time command there. |

The machine's **Software** panel lists the coding tools it found and sets up missing ones. [Machines and setup](docs/guide/02-machines.md)

![Adding This computer in local mode and watching its machine software become ready](docs/images/local-machine.gif)

### Connect custom model providers

To route a coding tool through a company LLM gateway or 3rd-party endpoint, add it under the machine's **Providers**. Outpost supports Anthropic Messages, OpenAI Responses, OpenAI Chat Completions, and Google Gemini endpoints, keeps API tokens stored owner-only on the machine, and lets each session pick a compatible provider and default model. [Providers](docs/guide/02-machines.md#providers)

![Adding a Company Gateway provider on Workstation and selecting it for a new Claude Code session](docs/images/providers.gif)

### Start, resume, and fork sessions

On a machine's page, choose **New session** and give the task a name, a project directory, and a coding tool. You can come back to the session later, start a fresh conversation in it, or fork it into its own Git worktree to try another approach. Desktop's session picker creates sessions too, and so does `outpost new` in a shell on the machine. [Sessions and conversations](docs/guide/03-sessions.md) · [Machine CLI](docs/guide/05-machine-cli.md)

![Creating a Codex session named Release notes in the Atlas project and seeing it in the machine's session list](docs/images/new-session.gif)

## Open sessions in any browser

In the web app, **Connect → Web terminal** opens a session in a browser tab. It attaches to the same running session as Desktop, with the process and its scrollback, and it has search, session files, image paste, and uploads too. It's a web page, so it works on any client with a browser, with nothing to install. Answer an agent from the browser, then continue in Desktop where it left off.

![The web terminal in a browser showing Claude Code asking whether to push its branch, answering from the message box, and the agent opening a pull request](docs/images/web-terminal.gif)

## Let agents work together

In the web app's **Chat**, create a channel, add sessions from one or more machines, and @mention the agent that should respond. A builder and a reviewer can work in separate sessions while you follow their conversation in one place. Attach a checklist or a screenshot to a message so every agent in the channel works from the same reference.

![Creating a release-room channel, adding Builder and Reviewer, and choosing the reviewer with an @mention](docs/images/channel.gif)

Outside a channel, an agent can message another session directly with `message_session`, start a new session for a side task, or schedule a message to itself to check on a build later. Outpost delivers the message once the target agent is idle and routes its final reply back automatically. [Chat, schedules, and history](docs/guide/06-chat-and-logs.md)

![Claude Code on build-01 delegating a benchmark to Kimi Code on gpu-02 via message_session, Kimi running it automatically, and the reply returning to Claude Code](docs/images/desktop-delegate.gif)

## Follow activity across machines

The web app's **Logs and webhooks** page records machines joining, sessions starting, agents finishing turns, and messages between sessions. Filter the feed by type, text, or field, and bookmark the view. A webhook can send selected events to your own service. [Logs and webhooks](docs/guide/06-chat-and-logs.md#logs-and-webhooks)

## Sign in to more than one server

Outpost Desktop signs in to several servers and keeps them apart, such as the one that comes with the app and one your team runs. Their sessions open side by side, and the session picker searches all of them. Each server handles its own traffic, so agents on one server can't search or message sessions on another. [Run or host a server](docs/HOSTING.md)

![Outpost Desktop showing recent sessions from a local and a team server, searching for payments, and opening the matching session](docs/images/desktop-servers.gif)

## Run or contribute to Outpost

[Run a server from source or host one for a team](docs/HOSTING.md) · [Development setup](CONTRIBUTING.md) · [Record the demos](scripts/readme-demo/README.md) · [Architecture](docs/ARCHITECTURE.md) · [Security](SECURITY.md)

[MIT license](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md)

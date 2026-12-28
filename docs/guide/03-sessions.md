---
title: Sessions & Conversations
section: Core Concepts
order: 30
summary: Create, edit, monitor, fork, and recover sessions and conversations across coding tools.
---

# Sessions & Conversations

A **session** binds a friendly name, a project directory, a coding tool, and reusable launch settings on one machine. Sessions keep running in the background when you disconnect, and remember their conversation timeline across restarts.

## Creating a session

You can create sessions from three places:

1. **Web UI**: Select a machine in [Machines](/) and click **New session**.
2. **Outpost Desktop**: Press `Ctrl+Shift+O` (or `Cmd+Shift+O` on macOS) to open the session picker and click **+ New session**.
3. **Machine CLI**: Run `outpost new` right inside your project directory on the Linux machine. See [Machine CLI](05-machine-cli.md).

In the Web UI and Outpost Desktop, choose the session's directory on the machine. If it doesn't exist yet, Outpost asks whether to create it when you click **Create session**.

![Creating a Codex session for the Atlas project](../images/new-session.gif)

### Launch settings

Every session supports the same configuration:

- **Copy settings from**: pre-fill tool, instructions, model, max context window, reasoning effort, agent mode, arguments, environment variables, and MCP servers from an existing session on that machine.
- **Instructions**: extra system/developer instructions appended to the coding tool.
- **Model, Max context window, Reasoning effort & Agent mode**: override the model name, max context window (e.g. `200k`, `500K`, `1M`), reasoning effort (e.g. `low`, `medium`, `high`, `xhigh`, `max`), and Chat agent mode.
- **Arguments**: extra CLI flags parsed with Bash syntax (e.g., `--verbose`). Flags that hijack conversation selection (like `--resume`) are reserved for Outpost.
- **Environment variables**: `KEY=VALUE` pairs passed to both terminal and Chat drivers.
- **MCP servers**: standard `mcpServers` JSON objects (`stdio` command or `http` URL) merged alongside Outpost's built-in `outpost` MCP server.
- **Proxy**: **No proxy** (the default) or one of the machine's [proxies](02-machines.md#proxies). The session's Outpost process then opens a CONNECT proxy on `127.0.0.1` for as long as the session runs, and the coding tool gets `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY` pointing at it. Each connection is tunnelled through the machine's proxy unread, so the tool's TLS goes end to end. Only the coding tool and what it starts use it; the machine's connection to Outpost does not.

## Editing a session

Open **Edit session** from a session's **…** menu to update any session parameter after creation:

- **Name** and **Type messages from other sessions into the terminal** take effect immediately.
- **Coding tool**: switch the session to another installed coding tool on the same machine. Remembered conversation IDs from earlier tools are preserved on the session.
- **Project directory**: point the session at a different directory (with live path autocomplete).
- **Resume conversation ID**: choose a remembered conversation, enter a native ID directly, or click **Start fresh** to clear it so the next start begins a new conversation.
- **Launch settings & Edit source**: update instructions, model, mode, arguments, environment variables, MCP servers, or the proxy in the form or as a single JSON document via **Edit source**, with a live **Start command** preview.

> [!TIP]
> When you change a running session's harness, directory, conversation ID, or launch settings, Outpost prompts right after saving to **Close and restart now** or apply the changes **Later** on the next start.

## Session order and live status

- **Most recently used order**: Sessions across **Machines**, **Chat**, and **Outpost Desktop** are sorted by most recently used so active work stays near the top.
- **Live agent status (OSC 7501)**: Running sessions report live **Working** (including optional progress and detail text), **Waiting for you** (blocked on approval or input), and **Needs you** (turn finished) badges via the OSC 7501 Program Status Protocol. Unread **Needs you** badges stay latched until you return to the pane or click the badge to mark it checked.

## Forking a session

Choose **Fork** in a session's **…** menu on the web, or **Fork Outpost session…** in Outpost Desktop, from the right-click menu of the session's tab or terminal, or its pane's **…** menu. Both open New session filled in from the source: the same machine, coding tool, directory and launch settings, named "‹name› (fork)", with a fresh conversation. You can change any of it before you click **Fork session**.

- **Same directory**: leave **New Git branch** empty, and the fork works in the source's directory.
- **New Git worktree**: enter a branch, such as `feature/new-login`, and the directory moves to a worktree beside the source (`~/project-feature-new-login`) until you type one yourself; **Use suggested directory** brings the suggestion back. The branch starts at the source directory's current commit, and uncommitted changes stay in the source. Git must be installed, and an invalid repository, an existing branch or an existing directory stops the fork before any session is created.

## Managing and recovering conversations

Each session follows the conversation its coding tool is in: when you start a new one (`/new`, `/clear`), resume one (`/resume`) or branch one (`/branch`) in the session's terminal, Outpost makes it current and records the move in [Logs](/logs). When the coding tool starts again, after it exits, after **Restart now** or after a reboot, it reopens that conversation. Copies that run in the background, such as Claude Code's `/fork` copies and the sessions in its agent view, don't change the session's conversation. Open **Conversations** from a session's **…** menu to:

- **Resume** an earlier conversation in that session.
- **Move back** a conversation that was resumed in another stopped session.
- **New conversation** on a stopped session, so its next start begins a new conversation (useful when you want a clean slate or when a session's previous conversation moved elsewhere).

> [!NOTE]
> A conversation can belong to at most one active session at a time. If you delete a session that held a moved conversation, Outpost automatically restores ownership to its previous session.

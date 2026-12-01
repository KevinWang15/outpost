---
title: Welcome to Outpost
section: Getting Started
order: 10
summary: How Outpost connects your Linux machines, coding agents, terminals, and Chat into one workspace.
---

# Welcome to Outpost

![Outpost running coding sessions on a Linux workstation](../images/banner.png)

Outpost runs coding agents on your own Linux machines and keeps every session alive even when you close your laptop, switch devices, or lose Wi-Fi.

## How Outpost fits together

| Concept | What it is |
| --- | --- |
| **Machine** | A Linux host (workstation, VM, server, or WSL) where your repositories and coding tools live. |
| **Session** | A persistent coding-agent workspace bound to one project directory and one tool (Claude Code, Codex, Kimi Code, Antigravity CLI, DeepSeek Harness, Pi, omp, or Nex). |
| **Terminal** | A live interactive terminal attached to a session, in **Outpost Desktop** (native macOS/Windows app) or in your browser. |
| **Chat** | A structured conversation UI over the same sessions, plus multi-agent **Channels** and **Schedules**. |
| **Machine CLI** | The `outpost` command installed directly on your Linux machines to create, list, and auto-open sessions from any shell. |

> [!TIP]
> You can switch seamlessly between **Outpost Desktop**, the **Web terminal**, and **Chat** on the same session. Sessions are owned by the Linux machine, not the browser tab.

## Quick start

1. **Add a machine** in [Machines](/): connect over SSH (using your OpenSSH config) or enroll an outbound machine behind NAT. See [Machines & Setup](02-machines.md).
2. **Start a session** from the web UI, Outpost Desktop, or directly from a shell on the machine with `outpost new`. See [Sessions & Conversations](03-sessions.md) and [Machine CLI](05-machine-cli.md).
3. **Connect** using **Outpost Desktop** for tabs, split panes, local shells, and native search, or open the **Web terminal** from any browser or phone. See [Desktop & Web Terminals](04-terminals.md).
4. **Add your other servers** to Outpost Desktop, so the sessions on all of them open in one window. See [One terminal, every server](#one-terminal-every-server).

## One terminal, every server

Outpost Desktop signs in to as many Outpost servers as you like. Each server reaches its own machines, and Desktop puts all their sessions in one window: the same tabs, split panes, sessions picker and recent sessions.

```text
                Outpost Desktop on your work computer
                 │                                │
   Local Outpost server               Hosted Outpost server
   127.0.0.1:3000, local mode         outpost.example.com, public HTTPS
                 │ your SSH                       ▲ the machine dials out
   build-01, gpu-02                   Home workstation
   inside the company network         behind your home router
```

- **At work, local mode.** Run an Outpost server on your work computer. It needs no account, uses your own OpenSSH config and keys, and accepts connections only from that computer. It reaches every machine your computer can, including internal hosts behind the firewall or the VPN. Nothing is opened to the internet. Start one with `npm start` in an Outpost checkout; the README's **Run the local tool** has the details.
- **Everywhere else, hosted mode.** A hosted server has a public HTTPS address, user accounts and per-user SSH keys. A machine behind any router joins it by dialing out (**Run setup on the machine**), so you can reach it from anywhere, even from a computer behind another router. From your desk at work, your home workstation can work on an open-source project. The README's **Run a hosted service** explains how to host one.
- **Work stays at work.** Each server knows only its own machines, and servers never talk to each other. Desktop connects to each server directly and keeps them apart, so your work sessions run through the local server alone. No data from them goes to the public Outpost server. The Outpost MCP tools your agents use stay within their server too: history search, Chat and messages to other sessions only see that server's machines.

To add a server in Outpost Desktop, click the Outpost logo, enter its address under **Add a server** and choose **Sign in with browser**. A local server's address is `http://127.0.0.1:3000`.

## Where to go next

- [Machines & Setup](02-machines.md): connect Linux hosts and manage coding tool installations.
- [Sessions & Conversations](03-sessions.md): edit session harnesses and directories, configure launch settings, track live status, fork sessions (optionally into Git worktrees), and manage conversations.
- [Desktop & Web Terminals](04-terminals.md): unified split-pane chooser, search, scrollbar, clipboard, image paste, experimental interactive SSH bridge, and mobile web terminal.
- [Machine CLI](05-machine-cli.md): launch sessions from any terminal with an interactive TUI or scriptable flags and automatic tab opening.
- [Chat, Schedules & Logs](06-chat-and-logs.md): multi-agent channels, scheduled runs, cross-machine history search, and webhooks.

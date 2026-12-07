---
title: Welcome to Outpost
section: Getting Started
order: 10
summary: Connect your machines, coding agents, and terminals in one workspace.
---

# Welcome to Outpost

An Outpost session runs a coding tool in a project directory on a machine you choose. It can keep working while your terminal is closed. When you come back, Outpost Desktop or the web terminal can reattach to the running process.

## Quick start

1. Download the bundled app for macOS, Windows, or Ubuntu Desktop and launch it. It includes Node.js and starts your local server at **http://127.0.0.1:6620**. [Download Outpost](https://github.com/KevinWang15/outpost/releases/latest)
2. Open [Machines](/) on your local server and select **This computer**. If it’s missing, choose **Add a machine → Add local machine**. Check **Software** for your coding tool. [Machines & Setup](02-machines.md)
3. Choose **New session**, enter a name, select your tool and project directory, then choose **Connect**. You can also create sessions from Outpost Desktop or by running `outpost new` in a shell on the machine. [Sessions & Conversations](03-sessions.md)
4. Open the terminal in Desktop or a browser. The machine owns the session and keeps its files. [Desktop & Web Terminals](04-terminals.md)

## One terminal, every server

Outpost Desktop can sign in to several servers. Each one manages its own machines, sessions, and history. Desktop connects to each server directly and lets you put their terminals side by side.

![Searching across a local and hosted server and returning to a split workspace in Outpost Desktop](../images/desktop-servers.gif)

For example, a local server on your work computer can use your OpenSSH configuration to reach a build host over the company VPN. Your home workstation can connect out to a hosted server. You can open sessions from both in one Desktop window. Each server handles its own traffic, including requests from agents to search history or message another session.

To connect another server, click the Outpost logo, enter its address under **Add a server**, and choose **Sign in with browser**. The bundled local server uses port 6620. The default for a server run from a source checkout is port 3000. [Running a server](https://github.com/KevinWang15/outpost/blob/main/docs/HOSTING.md)

## Where to go next

- [Machines & Setup](02-machines.md) covers local machines, SSH, outbound connections, and coding tool installation.
- [Sessions & Conversations](03-sessions.md) covers launch settings, conversation history, and forks into Git worktrees.
- [Desktop & Web Terminals](04-terminals.md) covers split panes, search, clipboard, files, and phone controls.
- [Machine CLI](05-machine-cli.md) shows how to create and open sessions from a shell.
- [Chat, Schedules & Logs](06-chat-and-logs.md) covers channels, scheduled prompts, history search, and webhooks.

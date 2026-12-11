---
title: Chat, Schedules & Logs
section: Tools & Workflows
order: 60
summary: Collaborate across sessions in Chat channels, automate runs with schedules, search history via MCP, and stream Logs to webhooks.
---

# Chat, Schedules & Logs

Beyond raw terminals, Outpost provides a structured **Chat** workspace, scheduled prompts, cross-machine history recall, and an audit **Logs** feed with webhook delivery.

## Outpost Chat and Channels

Open [Chat](/chat) from the sidebar to converse with any session in a clean turn-by-turn UI:

- Switch models, adjust agent modes, inspect tool calls, attach files, and approve permissions right from Chat.
- Sessions in the Chat sidebar are ordered by most recently used so active conversations stay at the top.
- Create **Channels** with multiple sessions from one or more machines and coordinate them using `@handles` (for example `@backend` or `@all`).
- Manage a session's conversations (resume, move back, or start a new conversation) directly from the session header menu.

![Creating a channel and mentioning a reviewer](../images/channel.gif)

Attach a file to a channel message and open its preview directly in the conversation.

![Sharing a Markdown checklist and opening its formatted preview](../images/shared-files.gif)

## Direct agent-to-agent messaging

Outside a channel, any managed session can delegate work directly to another session (on the same machine or across machines) using Outpost's built-in `message_session` and `start_session` MCP tools. Outpost queues the message, types it in once the target agent is idle and you aren't typing, and routes the target's final reply back to the calling session automatically.

![Claude Code on build-01 delegating a benchmark to Kimi Code on gpu-02 via message_session and receiving the reply automatically](../images/desktop-delegate.gif)

## Schedules

Attach recurring or one-time **Schedules** to a session from its menu (**Schedule a task**):

- Prompts are delivered automatically on the configured cadence, or once at the chosen time.
- Agents can schedule messages to their own session with the Outpost MCP tool `schedule_task`, for example to check on a build later. These appear in the same list, marked as set up by the session, and you can change or delete them.
- For terminal sessions, message delivery follows the session's **Type messages from other sessions into the terminal** checkbox. When it is on, messages are typed in when the agent is idle and you are not typing. When it is off, they wait until you choose **Deliver now**.

## Cross-machine history recall (Outpost MCP)

Outpost automatically exposes a built-in `outpost` MCP server to your coding agents, except Nex in a terminal. Agents can search indexed transcripts across all of your machines and tools (Claude Code, Codex, Kimi Code, Antigravity CLI, DeepSeek Harness, Pi, omp, and Nex) using keyword, semantic, or mixed search and read surrounding turns.

## Logs and webhooks

Open [Logs and webhooks](/logs) to monitor:

- **Agent status**: when sessions start, work, finish turns, or fail.
- **Messages**: deliveries across sessions, channels, and schedules.
- **Sessions & Machines**: lifecycle events, setup runs, and connectivity errors.
- **Webhooks**: forward selected log events to any HTTP endpoint in real time, as a POST with Outpost's own JSON body. Services that expect their own format, such as Slack or Discord, need a relay in between.

Filter by activity type, severity, text, or a field. Bookmark the resulting URL to revisit the same view.

![Filtering the activity feed to events for Workstation](../images/activity.gif)

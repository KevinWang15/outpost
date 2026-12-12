---
title: Chat, Schedules & Logs
section: Tools & Workflows
order: 60
summary: Collaborate across sessions in Chat channels, automate runs with schedules, search history via MCP, and stream Logs to webhooks.
---

# Chat, Schedules & Logs

Beyond raw terminals, Outpost provides a structured **Chat** view, scheduled prompts, cross-machine history recall, and an audit **Logs** feed with webhook delivery.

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

Outside a channel, any managed session can inspect available tools, providers, proxies, and templates with `list_session_options`, create or fork sessions with full human-user settings (including CLI `args` such as `--dangerously-skip-permissions`, `model`, `context_window`, `reasoning_effort`, `provider`, `proxy`, `env`, `mcp_servers`, `template`, and `fork_from`) using `start_session`, adjust or restart peer sessions with `update_session` / `stop_session` / `new_conversation` / `delete_session`, and delegate work directly across machines using `message_session` and `read_session`. Outpost queues each message, types it in once the target agent is idle and you aren't typing, and routes the target's final reply back to the calling session automatically.

![Claude Code on build-01 delegating a benchmark to Kimi Code on gpu-02 via message_session and receiving the reply automatically](../images/desktop-delegate.gif)

## Schedules

Attach recurring or one-time **Schedules** to a session from its menu (**Schedule a task**):

- Prompts are delivered automatically on the configured cadence, or once at the chosen time.
- Agents can schedule messages to their own session with the Outpost MCP tool `schedule_task`, for example to check on a build later. These appear in the same list, marked as set up by the session, and you can change or delete them.
- For terminal sessions, message delivery follows the session's **Type messages from other sessions into the terminal** checkbox. When it is on, messages are typed in when the agent is idle and you are not typing. When it is off, they wait until you choose **Deliver now**. In Outpost Desktop, you can also click **View pending** on the waiting banner to inspect queued messages in delivery order, copy them, or delete entries before delivery.

## Search your conversation history

Open **History search** in the web sidebar, enter a word, error message, or question, and press Enter. **Mixed** combines text and semantic matches. Choose **Keyword** to require every term in the same message, **Exact phrase** for a continuous string, or **Semantic** to search by meaning, including across languages. Filter by machine, agent, or role and sort by relevance or date.

Select a session to see the matching message and nearby turns. If several messages match, choose **View matches** to browse them. Use **Earlier messages** and **Later messages** to follow the conversation, then **Back to match** to return. For long tool output, the viewer starts near the match. Use **Previous part** and **Next part** to read more.

**Open in Chat** takes you to an Outpost-managed session. **Index & settings** lets you check indexing progress and manage the local model without losing your results.

## Cross-machine history recall (Outpost MCP)

Outpost automatically exposes a built-in `outpost` MCP server to your coding agents, except Nex in a terminal. Agents can search indexed transcripts across all of your machines and tools (Claude Code, Codex, Kimi Code, Antigravity CLI, DeepSeek Harness, Pi, omp, OpenCode, and Nex) and read surrounding turns.

Use `keyword` for terms that can appear anywhere in one message and `substring` for a continuous phrase. Both ignore case and can match across indexing boundaries. Set `role` to `user` to find a request or `tool` to find text from a file, command, or log. The default `mixed` mode combines text matches with local semantic search, including for Chinese questions without spaces. If a cross-language search misses, try a phrase in the language of the original conversation.

Follow a match with `read_context` to check later replies and corrections. For example, if `发票预览最后改成了几号端口？` finds the original question, the next turns can contain both the proposed port and its replacement. While semantic indexing is pending, try a short phrase from the original request such as `电子发票`.

For a single ASCII path or identifier containing a digit, path separator, period, or underscore, `mixed` uses text search alone by default. Leave `minSimilarity` unset for automatic filtering of weak semantic matches. Setting it explicitly requests a semantic lookup even for identifiers and uses the supplied raw cosine threshold. Text matches remain eligible regardless of their similarity score.

Outpost indexes up to 1,048,576 characters per message. It splits dense passages into overlapping windows that fit the local model. Long tool results contribute their opening and closing indexed passages to semantic search. Use text search to find details in the middle. Pass a result’s `cursor` and `snippetOffset` as `cursor` and `offset` to `read_message` to read from the match. When `sourceTruncated` is true, the rest can be read while the source machine is online. Native records larger than 8 MiB are skipped with a warning.

## Logs and webhooks

Open [Logs and webhooks](/logs) to monitor:

- **Agent status**: when sessions start, work, finish turns, or fail.
- **Messages**: deliveries across sessions, channels, and schedules.
- **Sessions & Machines**: lifecycle events, setup runs, and connectivity errors.
- **Webhooks**: forward selected log events to any HTTP endpoint in real time, as a POST with Outpost's own JSON body. Services that expect their own format, such as Slack or Discord, need a relay in between.

Filter by activity type, severity, text, or a field. Bookmark the resulting URL to revisit the same view.

![Filtering the activity feed to events for Workstation](../images/activity.gif)

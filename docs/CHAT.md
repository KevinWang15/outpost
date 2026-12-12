# Outpost Chat

Outpost opens the Machines page at `/`. Select a machine to manage sessions
and open a coding tool’s terminal. Choose **Chat** in the sidebar or **Open in chat**
on a session to work with streamed replies, agent steps, and permission requests.
Chat also supports channels and schedules. Each session still runs on its machine
and keeps its conversation when you switch interfaces.

Chat, channels and schedules work over either machine connection.
The Outpost instance can open SSH itself or use the persistent outbound connection established
during enrollment. A channel mention or scheduled prompt can reach the agent with every viewer
closed. [V3 connectivity design](V3.md#what-the-connection-carries)

## Principles

1. **The coding tool's own protocol.** When Chat starts an agent, the chat host speaks
   the Agent Client Protocol (ACP v1) over local stdio to the tool or its adapter.
   [Agent Client Protocol](https://agentclientprotocol.com)
2. **One agent can serve both views.** The first explicit start chooses the native CLI or its ACP agent. Opening another view attaches to that running process. When the CLI owns the session, Chat follows its native conversation records, the prompts and the agent's messages (tool steps and reasoning stay in the terminal), and sends prompts through the terminal delivery queue. When ACP owns it, Terminal renders the same journal as Chat and submits prompts and approvals to the same host. Keyboard drafts belong to each viewer. A pending approval can be answered once.
3. **The machine owns the chat**, as it owns the terminal. A chat host on the
   machine keeps the agent, its prompt queue and its history while browsers,
   machine connections and the Outpost server come and go.
4. **ACP inside, Outpost envelope around it.** Payloads are ACP types. The
   envelope adds what one ACP client connection lacks: sequence numbers, many
   viewers, a prompt queue, and who a prompt came from.
5. **Outpost composes, the agent decides.** Channels, session messages and
   schedules become ordinary prompts with a short `[Outpost: …]` header, then
   what was asked, then how to answer (`crates/outpost-server/src/chat/transcript.rs`). The header
   and what was asked title the conversation. Agents use Outpost only through
   its MCP tools; their replies are their own turns.

## Components

When the session is running through ACP, both the host and the coding tool run on the machine.

```text
browser at /chat
        ⇅  one WebSocket per page: /api/chat (session lists, journals, actions)
Outpost server: ChatHub, which links to chat hosts, channels, deliveries, schedules
        ⇅  the machine connection, as for terminals: a chat stream through the node
machine: outpost-terminal chat-serve (one per session, persistent)
        ⇅  ACP over stdio
coding tool's ACP server: claude-agent-acp · codex-acp (bundled) · kimi acp · dsh · agy acp · Pi bridge · omp acp · opencode acp · nex acp
        ⇅  the tool's own CLI and native store
```

| Piece | Code | Role |
| --- | --- | --- |
| Chat host | `machine/chat.ts` | The persistent ACP client of one session: starts the tool's ACP server, opens the native conversation and records a new one in the session, queues prompts, journals updates, answers permission requests from viewers |
| Host contract | `shared/chatHost.ts` | Envelope messages, the journal both ends apply, bounds |
| Transcript model | `shared/chatTranscript.ts` | Turns and items for display, live or replayed |
| Node | `machine/sessionView.ts`, `machine/launch.ts` | Opens both views of the running agent and serializes concurrent first starts |
| Harness adapters | `chat`, `chatResumable`, `chatServers` in `machine/harnesses/` | How each tool serves ACP |
| Server | `backend/chat/` | Links, hub (routing), store, socket, tokens |
| Web app | `frontend/chat/` | The browser chat UI |
| Desktop | `desktop/native/workspace/home.rs` | Opens the server’s Machines page in the system browser, with Chat in the sidebar |

## Coding tools over ACP

| Tool | ACP server | Installed by |
| --- | --- | --- |
| Claude Code | Official `@agentclientprotocol/claude-agent-acp` npm package, run with the machine's own `claude` (`CLAUDE_CODE_EXECUTABLE`) | Installed separately on the machine with Node.js 22 or newer and npm at the version pinned in `shared-data/chatAgents.json`. The native CLI can start without the ACP adapter. |
| Codex | Official `codex-acp`, run with the machine's own `codex` (`CODEX_PATH`) | Bundled in Outpost machine service (`outpost-terminal agent codex`), fetched with an integrity pin by `scripts/vendor-agents.mjs` |
| Kimi Code | `kimi acp`, through `outpost-terminal agent kimi` | Kimi itself |
| DeepSeek Harness | `dsh --profile acp`, through `outpost-terminal agent deepseek` | DeepSeek itself |
| Antigravity CLI | `agy acp`, through `outpost-terminal agent antigravity` | Antigravity CLI itself |
| Pi | Outpost's bridge to `pi --mode rpc` (`outpost-terminal agent pi`); Pi has no ACP server | Pi itself (npm) |
| omp | `omp acp` | omp itself |
| OpenCode | `opencode acp` | OpenCode itself (npm) |
| Nex | `nex acp`, through `outpost-terminal agent nex` | Installed beforehand; Outpost has no installer for it |

The Claude adapter depends on Anthropic's proprietary Agent SDK. Outpost does not
redistribute it. SSH setup can reuse an installed adapter or transfer
an operator-approved copy of the official release to a restricted machine. The release
archive's own `claude` is removed after installation. Codex's adapter and its
dependencies are Apache-2.0/MIT/BSD JavaScript using only Node built-ins.

Session instructions (part of the session's configuration) are sent as ACP
`systemPrompt` in `append` mode. Claude Code, Codex and Antigravity CLI advertise
it, and so does Outpost's Pi bridge (as `--append-system-prompt`); Kimi,
DeepSeek, omp and Nex do not, and the chat says so. OpenCode reads the same
session instructions file in Chat and Terminal through its per-process
configuration. The session's MCP servers
follow Outpost's in `mcpServers` (for Kimi, Outpost's plugin supplies Outpost's
server, so `mcpServers` carries only the session's); servers by URL only when
the agent advertises `mcpCapabilities.http`, and otherwise the chat names the
ones it left out. After `session/new` or `session/load` (and for **New
conversation**), the host selects
the session's model and mode: the agent's `model` or `mode` select option whose
value, or name ignoring case, matches, falling back to ACP modes for the mode. A
choice the agent does not offer is reported as a warning in the chat. Like other
configuration, an edit applies when the chat host next starts; its `status`
reports the revision it runs.
The chat host advertises no file-system or terminal client capability: tools
use their own. It declares `_meta.terminal_output_delta`, the convention Codex
uses to stream command output.

## Conversations

A session's timeline lists its native conversations; the last is current. A
chat host opens the current one with `session/load` when the tool can load it
(`chatResumable`); the agent replays its history as ACP updates. A new Claude
conversation has no transcript until its first prompt, so the host starts it
with `session/new` and records the agent's id as the session's current
conversation before it accepts prompts. A restart therefore always finds the
conversation. The `new` request (**New conversation** in the session's actions)
starts another conversation the same way, like `/new` in a terminal.
**Conversations** resumes an earlier one: the chat stops, the session switches,
and the chat starts again in it.

## The chat host

`outpost-terminal chat-serve` reads its launch configuration on stdin, listens on
`~/.outpost/chats/<session>.sock` (owner-only), and outlives its viewers. After
ten minutes with no viewer, no turn, no request waiting for approval and no
unseen reply, it stops; Start in chat or the next message starts it again in
the same conversation. Its `status` reports its state and the same `SessionActivity` as
terminal sessions, so Machines and Chat show the same activity. **Stop coding tool**
ends either driver.

Requests (`shared/chatHost.ts`): `hello`, `prompt` (with a key: a retried key
is the same turn), `cancel`, `unqueue`, `permission`, `config`, `mode`, `new`,
`seen`, `note`, `ping`; one-shot `status`, `seen`, `stop` and `file` without
hello.

**Journal.** Entries are `queued`, `unqueued`, `started`, `ended`, `update` (an
ACP `SessionUpdate`), `permission`/`resolved`, `history` markers, `notice` and
`file`. The
host assigns sequence numbers; a viewer applies the same entries in order with
the same `ChatJournal`, so streamed text chunks and tool reports coalesce
identically on both ends. A gap means resubscribe. The journal keeps 20,000
entries or 16 MiB of UTF-8 JSON, so a snapshot always fits one 32 MiB
frame, dropping the oldest like terminal scrollback; the native
store still has the whole conversation. Tool reports and other agent data are
bounded per field; image bytes in prompts are not journaled (only their
metadata), and an image the agent replies with is kept up to 5 MiB.
Latest-value state (mode, config, commands, usage, title, activity) is `ChatInfo`,
replaced rather than journaled.

**Activity.** Working while a turn runs or waits in the queue, Waiting during a
permission request, Error after a failed turn or a stopped tool, Needs you after
a reply nobody has seen (channel replies are read in their channel instead).

## Server

`ChatLink` is the server's one connection to a session's chat host, shared by
every viewer and by routing. It mirrors the journal, reconnects without
restarting a stopped tool, and closes a minute after nothing needs it (no
viewer, no delivery in flight, no running turn). Like a terminal connection, it
pings a host that has sent nothing for 15 s and replaces a connection silent
for 30 s (60 s before the host's welcome); any byte counts, so a large
snapshot on a slow link is not mistaken for silence.

`ChatHub` keeps, per owner, the session list across machines (polled every 15 s
while a page is open, with live chat activity merged in), handles, channels,
deliveries, threads and schedules. The server keeps this state in `outpost.sqlite`.
It saves each composed prompt before sending it and recovers unfinished deliveries
when it restarts.

**Channels.** Members reply only when mentioned (`@handle`, or `@all`). Each
mentioned member gets one prompt with the channel messages it has not received
(at most 30 / 16 KiB, newest kept), and its turn's final message is posted back.
A reply that mentions another member passes the conversation on; chains stop
after 6 hops or 12 deliveries per user message, with a notice. A member mentioned
again while working gets the newer messages after its turn.

Open the member count in the channel header to find, add, or remove sessions.
Each edit applies just the selected additions and removals. Deleting a session
removes it from every channel and leaves a notice with its handle. Earlier
messages stay in the transcript. A successful machine inventory also cleans up
sessions deleted outside the server. An unavailable machine keeps its members.

**Session messages.** Outpost's MCP server (`crates/outpost-machine/src/mcp.rs`) serves
`list_machines`, `list_session_options`, `list_sessions`, `message_session`,
`read_session`, `start_session`, `update_session`, `stop_session`,
`new_conversation`, `delete_session`, `post_to_channel`, `fetch_file`,
`alert_user`, the schedule tools and the history tools to every session, in Chat
or in a terminal (a Nex terminal gets none: Nex connects MCP servers only when
you turn them on with `/mcp`). The MCP process reads the machine's current
enrollment and sends the caller's session ID and request through its node to the
server's Chat hub. `list_session_options` discovers installed coding tools,
configured providers and proxies (without secrets), saved session templates
(with Liquid variables), and optional directory suggestions. `start_session` has
full human-user parity (custom CLI `args` such as
`--dangerously-skip-permissions`, `model`, `context_window`, `reasoning_effort`,
`mode`, `instructions`, `env`, `mcp_servers`, `provider`, `proxy`, `delivery`,
`template`/`template_variables`, `fork_from`/`fork_branch`, `copy_from`, and
optional first `message`), and `update_session` / `stop_session` /
`new_conversation` / `delete_session` manage peer sessions while blocking
self-termination. The recipient works in its own terminal (or chat for chat-only
tools, or if already running in chat); in a terminal, the message is typed in when
the agent is idle and the user has no draft. Manual delivery waits for **Deliver
now**. The final message returns to the sender as a new turn. A thread allows 6
messages. `start_session` creates the recipient first: when given a message, it
starts in its own terminal (or chat for chat-only tools) with the message, and the
activity log records which session started it.

**Under failures.** The server uses the delivery ID to correlate acknowledgements,
journal events and terminal receipts. A late event cannot reopen a completed or
failed delivery. For a direct session message the server records the outcome and
queues the reply or failure notice in one SQLite transaction. A reply is itself
a delivery and never generates another automatic reply.

- **Chat.** The server saves the host instance before writing the prompt. After a
  disconnect it looks for the prompt key in the host journal. A queued turn
  can be tracked even if the acknowledgement was lost. If the key is missing,
  the server retries only on the same instance with a complete journal.
  A different host or a truncated journal can make the outcome uncertain.
  In that case the sender should check before retrying.
- **Terminal.** The terminal saves the queue before acknowledging a message and
  marks it typed before pasting it. The server polls by key, including after an
  ambiguous send or server restart. A lost response does not trigger another paste.
  The machine can return a final receipt even after the terminal exits. A clean
  exit fails messages still waiting for submission. If the terminal crashes
  between recording a paste and submitting it, the message may never run.
- The server reconnects to unfinished deliveries on startup. The integration
  test in `crates/outpost-server/tests/phase6_integration.rs` exercises the
  MCP round trip through both chat and terminal sessions.
- While its machine is not connected, an agent's Outpost tool call waits up to
  20 s for the node's endpoint. A call whose connection drops after it was sent
  fails with an error the agent sees; it may have run, and the agent decides
  whether to try again.
- The composer keeps one key for a draft until the server accepts it, so
  sending the same draft again is recognized: by the chat host's prompt keys in
  a session, and by the key stored with each channel post, also after a server
  restart.

**Files.** Both directions use the session's file store on its machine
(`~/.outpost/files/<session>`, at most 100 files and 2 GiB, 256 MiB each, or
512 MiB for files uploaded from a terminal);
files stay until removed. The session header's Files panel lists all of them.
Pages read files over HTTP with their chat grant
(`/api/chat/files/:target/:session`).

- *From the agent.* It shares a file with Outpost's `publish_file` MCP tool (or
  `outpost publish FILE`). An ACP chat host records a `file` journal entry in the
  running turn. A native terminal worker records the file in the active delivery
  receipt. For either kind of agent, a channel reply carries the files published
  during that reply. They remain available when the server reconnects.
- *To the agent.* The composer uploads each attached file (any type) on send:
  `POST /api/chat/files/:target/:session?name=…` with the raw bytes, stored on
  the machine. The prompt carries the file IDs, at most 8. The chat host turns
  each into an ACP `resource_link` to the stored file (`file://…/content/<name>`,
  with the file's metadata in `_meta.outpost.file`), which every ACP agent
  accepts; the agent reads it with its own tools. When the agent advertises
  `sessionCapabilities.additionalDirectories`, the session's file store is added
  to its session so those reads need no extra permission. Images up to 5 MB are
  also sent inline, read when the turn starts, if the agent accepts images.
  No upload goes through the model's context as text, and the server holds no
  prompt bytes.
- *In channels.* A post's attachments are uploaded first
  (`POST /api/chat/channels/:channel/files?name=…`, staged for an hour) and kept
  with the channel on the server (`<workspace>/chat/files/<channel>/`); members'
  published files stay in their sessions. When a member is delivered messages
  that carry files, the hub copies them into the member's own session files
  (newest first, at most 8). The ACP agent receives resource links. A terminal
  agent receives readable paths in its prompt. The prompt names each message's files and lists
  any that could not be copied.

**Schedules.** A schedule runs once, at or after a time, or repeats: the Outpost
instance evaluates five-field cron in an IANA time zone (`shared/cron.ts`) and
fires at most once per matching minute. A one-time schedule turns off as it
fires, so a restart cannot run it twice, and is removed once it has run; one
that failed stays, turned off, with its error. The user sets up schedules in
Chat. A session's agent can set up schedules that send to its own session with
`schedule_task`, list them with `list_schedules` and cancel its own with
`cancel_schedule`. Those are marked as the session's (`createdBy`); a session
can have 10, and a repeating one runs at most every 10 minutes. To deliver the prompt
to the selected session, it must be running and able to reach that machine when delivery
is due. A hosted instance can do this while the user's laptop sleeps. A local instance
needs its computer awake. An unreachable machine produces a delivery failure.

**Authorization.** Browser pages use their login cookie; the socket is subject
to the same origin checks as every route.
Uploads are buffered (at most two at a time per account) before they are stored.

## Limits and known gaps

- Schedules fire only while the Outpost server runs. A repeating schedule does not
  catch up on missed times; a one-time schedule runs when the server is next running.
- A chat host does not survive a machine reboot or a crash of the tool; Start in
  chat or the next message starts it again and the conversation continues.
- Terminal arguments (`args`) do not apply to chat; the agent's mode and
  model are chosen in the chat instead.
- Server-side Web Push is not implemented. The [native mobile apps](../mobile/README.md)
  currently support terminal sessions. [Agent needs you notifications](MOBILE-NOTIFICATIONS.md)
  are proposed for the mobile beta.
- A prompt whose host restarted before confirming it is reported as possibly not
  run; Outpost cannot tell whether the old process started it. A message typed in
  a session's chat is never resent automatically: if its confirmation is lost the
  page says so, and the journal shows whether it was queued. Sending the same
  draft again cannot run it twice unless the chat host also restarted.
- An agent's Outpost tool call fails if its machine is not connected within 20 s.
- File cards are journal entries, so turns replayed from the native history
  after a chat host restart show none (an attachment shows as the tool's own
  link text); the Files panel still lists the files.
- A file attached to a message is stored when the message is sent. If sending
  then fails and the draft is dropped, the file stays in the session's files
  until removed. Session-to-session messages (`message_session`) carry no files;
  a session copies another session's file with `fetch_file`.
- ACP v1 has no client-driven steering; a message sent while a turn runs waits
  in the queue.

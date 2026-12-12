# Coding tools and their providers' terms

Outpost runs coding tools that sign in to Anthropic, OpenAI and Google
accounts. This page records how it runs them, and why that stays within those
providers' terms. It was last checked against the terms in December 2026.

## How Outpost runs a coding tool

- **The official binary, unmodified.** Outpost starts the tool you installed
  (`claude`, `codex`, `agy` and the others) as its publisher ships it. It never
  modifies the tool's binary or injects code into it. When you run `ssh` from a
  Desktop terminal to a machine with Outpost, the SSH bridge puts small
  `claude`, `codex` and other command shims on that shell's `PATH`. Each shim
  starts the installed tool. On an enrolled machine it also adds Outpost's MCP
  server to Claude Code, Codex, Kimi Code, Antigravity CLI and OpenCode through their own
  options and plugin settings.
- **Only supported interfaces.** Terminals use each tool's documented flags,
  hooks, plugins, extensions and MCP configuration. Chat uses the Agent Client
  Protocol (ACP). Claude Code and Codex run through their official ACP
  adapters. OpenCode and omp run their own ACP servers. Kimi Code, DeepSeek Harness,
  Antigravity CLI and Nex run their own ACP modes behind a small Outpost relay
  that adjusts some messages. For Antigravity CLI it maps the session's
  instructions and MCP server capabilities onto `agy acp`'s own `_meta`
  fields. Pi has no ACP mode, so Outpost's own bridge drives Pi through
  `pi --mode rpc`.
- **Other tool commands.** Outpost uses `codex app-server` to list hooks and
  grants trust only to its own session-start and stop commands. The stop hook
  checks the last reply locally for visualization files to add to Session files.
  Outpost asks the ACP modes of Kimi Code and DeepSeek Harness to create a new
  session's conversation ID.
- **Your own sign-in, untouched.** Each tool signs in with its own flow and keeps
  its own credentials. Outpost never reads, copies, stores or forwards them, and
  never calls a provider's API itself.
- **No interception.** Outpost never terminates a tool's TLS or reads its
  traffic. A session proxy ([Proxies](guide/02-machines.md#proxies)) is a CONNECT
  tunnel that passes bytes through unread, so each tool's TLS runs end to end to
  its provider.
- **Local state only.** Where Outpost works with a tool's own files, it stays on
  the machine: it reads their transcripts for history, and registers its plugin
  where a tool lists plugins in its own settings (Kimi Code, Antigravity CLI).
  It never touches their credentials.

## By provider

| Provider | Terminals | Chat |
| --- | --- | --- |
| Anthropic | `claude`, with its flags, hooks and MCP configuration | `claude-agent-acp`, the ACP adapter built on the Claude Agent SDK, running the machine's own `claude` |
| OpenAI | `codex` | `codex-acp`, which drives Codex's documented `codex app-server` |
| Google | `agy` | `agy acp`, Antigravity CLI's own ACP mode, behind Outpost's relay |

- **Anthropic** permits signing in to the unmodified Claude Code binary with your
  own subscription. Its legal page also says products built on the Agent SDK
  should use API keys. Chat's adapter is the one Zed ships for its Claude Code
  agent, and Anthropic has kept ACP use working with subscriptions. To run Chat
  on an API key instead, set `ANTHROPIC_API_KEY` in the session's environment
  variables.
- **OpenAI** supports using a ChatGPT plan in third-party apps and documents
  `codex app-server` for integrations.
- **Google**'s Antigravity terms permit running the unmodified Antigravity
  harness through its supported interfaces, including "wrapping it with a
  third-party UI (e.g., via agent client protocol)".

## If the terms change

Chat's ACP path is the part most likely to be affected, starting with Claude Code
through `claude-agent-acp`. Terminals run each tool exactly as its publisher
intends.

## Sources

- [Claude Code: legal and compliance](https://code.claude.com/docs/en/legal-and-compliance)
- [What Anthropic's new Claude billing means for Zed users](https://zed.dev/blog/anthropic-subscription-changes)
- [Using your ChatGPT plan in other apps and sites](https://help.openai.com/en/articles/20001542-using-your-chatgpt-plan-in-other-apps-and-sites)
- [Codex app-server: Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source/codex-app-server)
- [Google updates Antigravity terms to avoid account bans](https://9to5google.com/2026/11/30/google-antigravity-terms-account-bans/)

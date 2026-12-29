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

## Session templates

Save any New Session configuration as a reusable **template** so you can spin up recurring workflows in one click on both the Web UI and Outpost Desktop:

- **Save as template**: Fill in New Session on the web or in Outpost Desktop, then click **Save as template** (to the right of **Create session** / **Create and open**). Give the template a name and optional description.
- **Use a template**: Choose a saved template from **Use a template** at the top of **New session**. Static templates fill the form immediately; templates that contain variables open a prompt asking for each variable's value with a live preview before filling the form.
- **Edit and manage templates**: On the web, expand the **Session templates** card on [Machines](/) — or click **Manage templates** inside **New session** — to create, edit, duplicate, or delete templates. In Outpost Desktop, click **Manage on web** to jump straight to the web template manager.

### Optional Liquid variables and filters

Templates work out of the box with plain static values. When you want a dynamic template, you can optionally use Liquid-style `{{ variable | filter: arg }}` expressions in any text field (session name, project directory, instructions, model, max context window, reasoning effort, agent mode, MCP servers JSON, arguments, and environment variable names or values):

```text
Session name:       {{ ticket | upcase }} - {{ feature | capitalCase | truncate: 40 }}
Project directory:  ~/projects/{{ repo | kebabCase }}
Instructions:       Implement {{ feature }} for {{ ticket | upcase }} targeting {{ env | default: 'staging' }}.
Environment var:    {{ env | constantCase }}_API_TOKEN={{ token }}
```

Outpost automatically scans all template fields and stores the unique variable names (e.g. `ticket`, `feature`, `repo`, `env`, `token`) as template metadata in first-appearance order — there is no separate schema to maintain. When you pick the template in **New session**, Outpost prompts for those exact variables.

Whitespace control (`{{- name -}}`) and literal blocks (`{% raw %}{{ literal }}{% endraw %}`) are also supported. Unrecognized double-brace patterns such as Go template flags (`{{.Names}}`) are left untouched.

#### Case-conversion filters (`change-case`)

Every [`change-case`](https://www.npmjs.com/package/change-case) transform is available as a pipe filter (in camelCase or snake_case):

| Filter | Aliases | Example (`"fooBar_baz HTTP"`) |
| --- | --- | --- |
| `camelCase` | `camel_case`, `camel` | `fooBarBazHttp` |
| `pascalCase` | `pascal_case`, `pascal` | `FooBarBazHttp` |
| `snakeCase` | `snake_case`, `snake` | `foo_bar_baz_http` |
| `kebabCase` | `kebab_case`, `kebab`, `paramCase`, `slug` | `foo-bar-baz-http` |
| `capitalCase` | `capital_case`, `capital` | `Foo Bar Baz Http` |
| `constantCase` | `constant_case`, `constant` | `FOO_BAR_BAZ_HTTP` |
| `dotCase` | `dot_case`, `dot` | `foo.bar.baz.http` |
| `noCase` | `no_case` | `foo bar baz http` |
| `pascalSnakeCase` | `pascal_snake_case` | `Foo_Bar_Baz_Http` |
| `pathCase` | `path_case`, `path` | `foo/bar/baz/http` |
| `sentenceCase` | `sentence_case`, `sentence` | `Foo bar baz http` |
| `trainCase` | `train_case`, `train`, `headerCase` | `Foo-Bar-Baz-Http` |

#### Standard Liquid filters

You can chain any combination of Liquid filters with `|`:

| Filter | Usage | Description |
| --- | --- | --- |
| `upcase` / `downcase` | `{{ name \| upcase }}` | Convert to uppercase or lowercase (`uppercase`, `lowercase` aliases) |
| `capitalize` | `{{ name \| capitalize }}` | Uppercase first character, lowercase the rest |
| `strip` / `lstrip` / `rstrip` | `{{ name \| strip }}` | Trim whitespace (`trim` alias for `strip`) |
| `strip_newlines` | `{{ text \| strip_newlines }}` | Remove `\r` and `\n` characters |
| `truncate` | `{{ name \| truncate: 10 }}` | Truncate to at most `N` characters with `...` (optional custom ellipsis: `truncate: 10, ''`) |
| `truncatewords` | `{{ text \| truncatewords: 5 }}` | Keep at most `N` words with `...` (optional custom ellipsis) |
| `replace` / `replace_first` / `replace_last` | `{{ s \| replace: 'a', 'b' }}` | Replace all, first, or last occurrence |
| `remove` / `remove_first` / `remove_last` | `{{ s \| remove: 'prefix-' }}` | Remove all, first, or last occurrence |
| `prepend` / `append` | `{{ s \| prepend: 'feat/' }}` | Add a prefix or suffix |
| `default` | `{{ env \| default: 'dev' }}` | Fallback value when a variable is left blank |
| `slice` | `{{ s \| slice: 0, 8 }}` | Substring/sublist by start index (negative counts from end) and length |
| `split` / `join` | `{{ s \| split: '/' \| join: '-' }}` | Split by delimiter (or into words when called with no argument) and join |
| `first` / `last` / `reverse` / `size` | `{{ s \| split: ',' \| first }}` | Inspect or reverse lists and strings |
| `url_encode` / `json` | `{{ host \| url_encode }}` | Percent-encode for URLs, or escape as a JSON string literal |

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

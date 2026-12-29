# `outpost-history-manager`

A **standalone** management tool (local Web UI, CLI, and opt-in stdio MCP server) for inspecting and pruning Outpost's indexed LLM session history across both **disk transcripts** and Outpost's **semantic database (`history.sqlite`)**.

> **Standalone by design**: This crate is self-contained and is **not** bundled into `outpost-server`, `outpost-terminal`, or Outpost's default MCP server.

---

## Features

- **Filesystem-first tree cross-referenced with `history.sqlite`**
  - Discovers all 8 Outpost harness stores (`claude`, `codex`, `kimi`, `deepseek`, `antigravity`, `pi`, `omp`, `opencode`) using Outpost's exact path resolution and SHA-256 source-key hashing (`sha256(machine_id \0 sha256(tool \0 home \0 path))`).
  - Shows exact disk size (primary + fallback/sibling transcripts), message/document/chunk/vector counts, embedding coverage, and per-file index status (`Indexed`, `Partial`, `Text only`, `Stale`, `Not indexed`, `DB orphan`, `Remote`).
- **Reliable recall & filtering (low false-positive cleanup)**
  - **By Project & Lineage**: groups conversations by working directory (`cwd`), Outpost session timeline, fork tree (ancestors/descendants), and native subagents.
  - **By Date**: groups all sessions by `YYYY-MM` → `YYYY-MM-DD`, with `After` / `Before` date pickers and `Older than 30d / 60d / 90d` presets.
  - **Content Search**: queries `history.sqlite` FTS5 (`chunks_fts`) with ASCII whole-word boundary filtering (so `"cat"` won't match `"catalog"`), role filtering (`User + Assistant`, `User only`, or `All`), and optional `+ Lineage` expansion.
  - **DB-Only / Orphans**: surfaces `history.sqlite` records whose underlying disk transcripts were already removed.
- **Complete, consistent deletion (disk + semantic DB)**
  - **Disk**: deletes primary transcripts *and* harness fallback/sibling files (Antigravity `transcript.jsonl` ↔ `transcript_full.jsonl`, older DeepSeek generations, and `DELETE FROM session` rows in OpenCode `opencode.db`) so Outpost does not immediately re-index a fallback on its next sweep, then prunes newly emptied leaf directories.
  - **Semantic DB (`history.sqlite`)**: atomically deletes `sources` / `messages` and garbage-collects all newly unreferenced `documents`, `document_chunks`, `chunks_fts` (using the FTS5 external-content `'delete'` command), `chunks`, `embedding_windows`, and `vec0` `embeddings` (with statically linked `sqlite-vec`), preserving any shared documents/chunks still referenced by surviving sessions.
- **Opt-in standalone MCP server (`outpost-history-manager mcp`)**
  - Lets an AI agent audit, recall related entries, inspect message excerpts, preview cleanup impact, and safely delete approved entries via a `confirmationToken` gate.

---

## Building

```bash
# Native build (Linux / macOS / Windows)
cargo build --release -p outpost-history-manager
```

Cross-compiling the standalone Windows `.exe` from Linux / WSL (requires `x86_64-pc-windows-gnu` target and `x86_64-w64-mingw32-gcc`):

```bash
cargo build --release --target x86_64-pc-windows-gnu -p outpost-history-manager
```

---

## Usage

### Local Web UI

```bash
# Start local Web UI on http://127.0.0.1:6625 and open in browser
outpost-history-manager --open

# Explicit history.sqlite path or custom port
outpost-history-manager --history-db /path/to/history.sqlite --port 6625
```

### CLI Scan

```bash
# Print filesystem tree + semantic DB summary and exit
outpost-history-manager --scan-only --max-depth 3

# Machine-readable JSON report
outpost-history-manager --scan-only --json
```

### Options

| Flag | Description |
| --- | --- |
| `mcp` | Run standalone opt-in stdio MCP (`2025-06-18`) server |
| `--host <ADDR>` | Bind address for Web UI (default: `127.0.0.1`) |
| `--port <PORT>` | Port for Web UI (default: `6625`; `0` picks an ephemeral port) |
| `--history-db <PATH>` | Explicit path to `history.sqlite` (auto-discovered under `~/.outpost` or WSL `/mnt/c/Users/*/.outpost` if omitted) |
| `--data-dir <PATH>` | Outpost server data directory (default: `$OUTPOST_DATA_DIR` or `~/.outpost`) |
| `--state-dir <PATH>` | Outpost machine state directory (default: `$OUTPOST_STATE_DIRECTORY` or `~/.outpost`) |
| `--machine-id <ID>` | Filter / match a specific machine ID in multi-machine `history.sqlite` |
| `--open` | Open the Web UI URL in the default browser |
| `--scan-only` | Print summary to stdout and exit |
| `--json` | With `--scan-only`, print full `ScanReport` as JSON |
| `--max-depth <N>` | Max tree depth for `--scan-only` text output (default: `3`) |

---

## Windows + WSL2 Setup

If `outpost-server.exe` runs on **Windows** (owning `C:\Users\<you>\.outpost\history.sqlite` on NTFS) while your coding agents also run inside **WSL2**:

1. **Run the native Windows `.exe`** (e.g. `C:\Users\<you>\.outpost\tools\outpost-history-manager.exe`) so `history.sqlite` is opened by the **same Windows OS/NTFS kernel** as `outpost-server.exe` (avoiding cross-OS SQLite WAL corruption over 9P `/mnt/c/...`).
2. **WSL disk access**:
   - If your enrolled WSL user is your WSL distro's default user, `outpost-history-manager.exe` accesses WSL transcripts directly over `\\wsl.localhost\<distro>\...` with no extra binary needed.
   - If your enrolled WSL user's home is unreadable via `\\wsl.localhost` (for example, Outpost enrolled `wsl:root@Ubuntu` with `/root` mode `0700`, while `/etc/wsl.conf` sets a non-root default user), place the Linux binary inside WSL at:
     ```bash
     ~/.outpost/tools/outpost-history-manager   # e.g. /root/.outpost/tools/outpost-history-manager
     ```
     The Windows `.exe` automatically detects it and delegates WSL disk `scan` / `delete` / `preview` through `wsl.exe -d <distro> -u <user> --exec <helper> wsl-bridge ...` while still keeping all `history.sqlite` reads/writes native on Windows NTFS.
3. **If you run the Linux binary inside WSL** while Windows Outpost has an active `-wal`/`-shm` on `/mnt/c/.../history.sqlite`, `outpost-history-manager` automatically falls back to an immutable read-only view and refuses DB writes until Windows Outpost is stopped.

---

## Opt-In Standalone MCP Server

`outpost-history-manager mcp` speaks MCP (`2025-06-18`) over stdio. It is **not** included in Outpost's default MCP — register it only when you want an agent to help audit and prune history.

### Available Tools

| Tool | Purpose |
| --- | --- |
| `get_overview` | Disk/DB totals, coverage, orphan counts, per-tool breakdown, top `cwd`s by size, monthly (`YYYY-MM`) breakdown |
| `list_entries` | Filter entries by `tool`, `status`, `cwd` / `cwdContains`, `pathContains`, `outpostSession`, `after` / `before` (`YYYY-MM-DD`), and `minDiskBytes` |
| `search_entries` | Exact-word FTS5 content search + metadata search + optional Outpost session/fork lineage expansion |
| `find_related` | Deterministically collect all conversations sharing an `itemId`'s Outpost session timeline, fork tree, subagents, and `cwd` |
| `inspect_entry` | Full disk + DB details plus `opening`, `latest` (paginated via `offset`), or query-`matches` message excerpts |
| `preview_delete` | Dry-run impact calculation returning a one-time `confirmationToken` bound to the exact `(itemIds, deleteFilesystem, deleteDatabase)` tuple |
| `delete_entries` | Permanently delete files and/or DB rows (requires valid `confirmationToken` from `preview_delete`; `vacuumDb` defaults to `false`) |
| `gc_and_vacuum` | Garbage-collect any remaining orphans and run SQLite `VACUUM` to physically shrink `history.sqlite` |
| `rescan` | Refresh disk + DB snapshot (or switch `historyDb` / `machineId`) |

### Client Registration Examples

**JSON (`mcpServers` — e.g. Claude Code, Antigravity CLI):**

```json
{
  "mcpServers": {
    "outpost-history-manager": {
      "command": "C:\\Users\\<you>\\.outpost\\tools\\outpost-history-manager.exe",
      "args": ["mcp"]
    }
  }
}
```

**TOML (`~/.codex/config.toml`):**

```toml
[mcp_servers.outpost-history-manager]
command = "C:\\Users\\<you>\\.outpost\\tools\\outpost-history-manager.exe"
args = ["mcp"]
```

*(On macOS/Linux, point `command` to your native `outpost-history-manager` binary path.)*

---

## Practical Cleanup Tips

- **Delete from both disk and DB**: if you uncheck *Delete from filesystem* while `outpost-server` is running, Outpost will re-index the surviving disk transcripts back into `history.sqlite`.
- **Defer `VACUUM` on multi-GB databases**: deleting rows + running orphan GC takes seconds and returns freed pages to SQLite's freelist for reuse. `VACUUM` physically rewrites the entire file (requiring ~2× temporary disk space and several minutes on a 10+ GiB DB), so it defaults to unchecked for large DBs — run **GC & Vacuum DB** once at the end when finished.

---

## Safety Guarantees

- **Confined filesystem deletes**: every file deletion validates canonical path confinement inside a discovered harness store root and refuses symlinks or non-regular files.
- **External-content FTS5 & `vec0` integrity**: deletes from `chunks_fts` using SQLite's `'delete'` command before deleting `chunks`, and statically links `sqlite-vec` so `vec0` deletions and `VACUUM` preserve full DB integrity.
- **Localhost-only Web UI**: binds to `127.0.0.1` by default, requires a per-launch CSRF token (`X-History-Manager-Token`) on all mutating endpoints, and sends `Cache-Control: no-store` + strict CSP headers.
- **Two-step MCP deletion gate**: `delete_entries` rejects any call without a matching `confirmationToken` issued by `preview_delete` for the exact same selection and flags.

---

## Development & Verification

```bash
cargo test -p outpost-history-manager
cargo clippy -p outpost-history-manager --no-deps --all-targets -- -D warnings
```

# Outpost Architecture (v2.0)

Outpost runs persistent AI coding sessions across local, SSH, WSL, and outbound machines, accessible from a web workspace and a native GPUI desktop application.

The server, machine service, shared terminal engine and native applications live in [one Rust workspace](../Cargo.toml). Packages inherit the workspace version and use one Cargo lockfile. The [iOS and Android apps](../mobile/README.md) share a Rust phone interface and use Desktop’s remote client and terminal renderer. Node.js and Vite build the browser React SPA and run frontend tests.

---

## Principles

1. **Zero privilege escalation.** Outpost never runs `sudo`, `doas`, `pkexec`, system package managers, or system-wide service managers. Machine installation, boot-start (`systemctl --user`, `crontab`, Windows Startup), sockets, and SQLite databases live entirely under the user's account (`~/.outpost`).
2. **Rust as single source of truth.** Wire protocols, validators, limits, cron scheduling, and harness definitions live in `crates/outpost-protocol`, exporting TypeScript types to `frontend/types/generated/` via `ts-rs` (drift-checked in CI).
3. **True multi-core concurrency & bounded memory.** The server runs on multi-threaded Tokio with `TCP_NODELAY`, concurrent SQLite WAL reader pools, dedicated blocking/compute pools for `scrypt`, ONNX embeddings, and filesystem walks, zero-copy `bytes::Bytes` binary framing, and streaming 256 MiB file transfers capped to a 4 MiB credit window.
4. **Full SQLite WAL persistence.** Both server (`outpost.sqlite` + rebuildable `history.sqlite`) and machine service (`machine.sqlite`) store structured operational state in ACID WAL SQLite databases rather than JSON files or ad-hoc locks.

---

## Unified Workspace Components

| Path | Role |
| --- | --- |
| `crates/alacritty_terminal` | Vendored `alacritty_terminal 0.26` with minimal read-only state getters for exact Checkpoint v1 capture. |
| `crates/outpost-protocol` | Wire DTOs (`#[serde(deny_unknown_fields)]`), validators, 5-byte binary frame codec (`bytes::Bytes`), multiplexed node protocol, OSC 7770/7502/SSH-bridge codecs, `ChatJournal`, IANA cron (`jiff`), mentions, and `ts-rs` TypeScript bindings. |
| `crates/outpost-vt` | Shared headless VT engine (`HeadlessTerm`), OSC 7501/7770/7502 & Kitty graphics scanners, and **Checkpoint v1** streaming VT capture/restore consumed by native viewers and Web `xterm.js`. |
| [`crates/outpost-client`](../crates/outpost-client/src) | Platform-neutral account API, browser sign-in, session creation, typed terminal events and socket state machines shared by Desktop and both phones. |
| [`crates/outpost-native-ui`](../crates/outpost-native-ui/src) | Shared GPUI theme and agent marks. |
| [`crates/outpost-terminal-view`](../crates/outpost-terminal-view/src) | Ordered VT and image updates, a remote viewer and drawing instructions for native terminal clients. Its optional `paint` feature provides the shared GPUI painter. |
| `crates/outpost-machine` | Single binary `outpost-terminal` (symlinked as `outpost`): `machine.sqlite` (WAL), multiplexed `node` daemon, persistent PTY daemon (`serve`), ACP chat host (`chat-serve`), native `agent codex` (`codex app-server` ↔ ACP v1) + 5 agent adapters, 9 coding harnesses, Rayon parallel history scanner, loopback proxy tunnel, Rustls TLS CA bundler, native OS clipboards (`x11rb`/AppKit/Win32), SSH bridge (`ssh-shell`/`ssh-wrap`), stdio MCP server, and CLI/TUI. |
| `crates/outpost-server` | Multi-threaded Axum/Tower HTTP+WS server with `rust-embed` SPA assets (`--features embed-client`), `outpost.sqlite` (WAL), `history.sqlite` (WAL + FTS5 trigram + static `sqlite-vec` + batched `ort`/`candle` embeddings), Local & Hosted deployments, SSH/WSL/Local/Outbound transports, Terminal Broker, SQLite Chat Hub, Native Activity Log + SSRF-safe webhooks, and `--supervise-local` mode for All-in-One. |
| `desktop/` | `outpost-desktop` (GPUI native terminal workspace using zero-copy typed `ServiceCommand`/`ServiceEvent` channels) and `outpost-all-in-one` (spawns sibling `outpost-server --supervise-local` detached with zero shell/Node runtime). |
| [`mobile/`](../mobile/README.md) | `outpost-mobile` provides the phone viewport, account, live terminal and shared GPUI screens. The iPhone executable and Android NativeActivity supply platform lifecycle, keyboard insets, browser callbacks and credential storage. |
| `shared-data/` | Static JSON tables embedded in Rust via `include_str!` and imported by Vite (`harnesses.json`, `harnessMarks.json`, `filePreviews.json`, `historyTools.json`, `pages.json`, `chatAgents.json`). |
| `frontend/` | React 19 + TypeScript + Vite + SCSS SPA, including `frontend/terminal/checkpointV1.ts` and native React `frontend/logs/ActivityLog.tsx`. |

---

## Supported Platforms & Machine Binaries

Machine binaries ship as **6 compact native/static executables** (`SHA256SUMS` verified):

- `outpost-terminal-linux-x64` (fully static musl — runs on glibc & Alpine/OpenRC without `libstdc++` or `libgcc`)
- `outpost-terminal-linux-arm64` (fully static musl)
- `outpost-terminal-darwin-arm64`, `outpost-terminal-darwin-x64`
- `outpost-terminal-windows-x64.exe`, `outpost-terminal-windows-arm64.exe`

All-in-One bundles `outpost-server` (with embedded `dist/client/`) plus all 6 machine binaries for air-gapped/offline local, SSH, and WSL setup.

---

## Deployment Modes

- **Local (`OUTPOST_MODE=local`)**: Loopback server (`127.0.0.1:6620` in All-in-One, `:3000` standalone), singleton `'local'` owner, auto-seeded "This computer" target preserving `workspace_meta.local_node_id`, user's OpenSSH config, and WSL2 `0.0.0.0` loopback-verified binding + FIFO keepalive.
- **Hosted (`OUTPOST_MODE=hosted`)**: Multi-tenant accounts with `scrypt` (`Semaphore(4)` + constant-time dummy verification), email verification & password reset (`smtp` via `lettre`, `webhook`, `engagelab`, `log`), per-account Ed25519 SSH keys generated in-process (`ssh-key` + `ed25519-dalek`), PKCE Desktop OAuth (`op_app_*`), strict CSP, and DNS-pinned SSRF protection on webhooks.

---

## Persistence Schemas (SQLite WAL)

### Server Operational DB (`<OUTPOST_DATA_DIR>/outpost.sqlite`)
WAL mode, 4 concurrent read-only connections + serialized writer:
- `settings` (`schema_version`, `connection_secret`), `users`, `web_sessions`, `account_tokens`, `desktop_logins`
- `targets`, `workspace_meta`, `machine_enrollments`
- `channels`, `channel_messages` (indexed `(channel_id, seq)` + unique partial `(channel_id, draft_key)`), `channel_reads`, `channel_cursors`, `deliveries`, `schedules`, `threads`
- `activity_logs` + `activity_logs_fts` (FTS5 trigram, rolling 50k cap/user), `machine_log_cursors`, `webhooks`

### Server Rebuildable History DB (`<OUTPOST_DATA_DIR>/history/<user_id>.sqlite`)
Separate WAL database with 4 concurrent readers + single writer:
- `settings`, `sources`, `documents`, `chunks`, `document_chunks`, `chunks_fts` (FTS5 trigram), `messages`, `embedding_windows`, `embeddings` (static `sqlite-vec 0.1.9` `vec0` cosine), `machine_chunks` (`WITHOUT ROWID` + partial unembedded index).
- Dedicated compute worker batches up to 32 passages/call via static `ort` (INT8 `multilingual-e5-small`) on Linux/macOS arm64/Windows and `candle` (`accelerate`) on Intel macOS, with `EmbedPriority::High` search queries preempting background backfill.
- Text search intersects matches at the document level. Semantic indexing uses overlapping windows of up to 512 E5 tokens including the prefix and special tokens. Each `embedding_windows` row maps a vector to a chunk and a character offset. Long tool results contribute their first and last indexed chunks.
- The v1 upgrade preserves existing vectors as first windows. A background pass checks potentially truncated chunks with the tokenizer and embeds missing windows. The original vectors remain searchable during this pass. New indexes use 64-vector storage blocks to reduce nearest-neighbor selection work. Existing indexes keep their storage layout to avoid copying every vector during upgrade.
- Mixed search combines text and semantic ranks by reciprocal rank fusion, counting each document once per method. Default semantic filtering uses the leading score and, for a full neighbor pool, separation from the weakest neighbor. A correction for Han passages is calibrated on the bilingual fixture. Explicit `minSimilarity` uses raw cosine instead. Returned similarity always uses raw cosine.
- The authenticated web endpoints `POST /api/history/search`, `POST /api/history/context` and `POST /api/history/message` call the same `HistoryHub::call` handlers as the MCP tools `search_history`, `read_context` and `read_message`. Both clients use the same signed cursors and machine access checks. Queries and cursors stay in request bodies, and responses use `Cache-Control: no-store`.

#### History retrieval and RAG benchmark

Run `npm run bench:history` with the local multilingual E5 model installed. The benchmark looks in the Outpost model cache under `OUTPOST_DATA_DIR` or `~/.outpost`. Set `OUTPOST_HISTORY_MODEL_DIR` to use a specific revision directory. Each run uses synthetic transcripts and temporary databases. Missing model files fail the full benchmark. Regular `cargo test` runs the text fallback and controlled vector tests offline.

- [Retrieval cases](../crates/outpost-server/tests/history_retrieval/retrieval.json) measure Recall@5, MRR@5, unrelated queries returning hits and p95 search latency. Chinese queries have an independent 80% recall floor and must use semantic search when the model is available.
- [RAG cases](../crates/outpost-server/tests/history_retrieval/rag.json) compare text fallback and mixed search on the same multi-turn conversations. The benchmark calls the server's MCP handlers for `search_history`, then `read_context` for up to three results, and `read_message` at the snippet offset for truncated hits. It measures how often the expected source and value appear in snippets and expanded context, plus p95 time for the full sequence.
- A deterministic reader extracts the latest inline code value from an assistant or tool turn in the top conversation. A correct answer requires the value and source to match. Unanswerable questions score separately on abstention. This isolates Outpost's contribution. Agent reasoning and free-form generation quality are outside the benchmark.
- Chinese and English scores are reported separately. Exact lookups must pass in both modes. Mixed search must recover evidence for at least 80% of Chinese cases and answer at least 75% of Chinese natural-language questions correctly. The cases cover Simplified and Traditional Chinese, mixed technical terms and questions answered in a different language.

### Machine Operational DB (`~/.outpost/machine.sqlite`)
WAL mode with OS `File::lock()` (`flock`/`LockFileEx`) for process singletons (`node-runtime`, `outbound`, `system-clipboard`, `software-install`):
- `installation`, `sessions`, `conversations`, `providers`, `proxies`, `session_activity`, `seen_completions`, `session_deliveries`, `machine_events` (monotonic `seq` cursor).

---

## Terminal Data Path & Protocols

1. **Multiplexed Machine Link (v2)**: One connection per `(userId, targetId)` over SSH `ControlMaster` stdio, local stdio, WSL stdio, or inbound WSS `/api/machine/connect`, framed with zero-copy 5-byte `C`/`D` headers and a `4 MiB` per-stream credit window.
2. **Terminal Broker** uses `/api/terminal?protocol=2` with a required attachment mode. A `control` viewer supplies `cols` and `rows`. A `follow` viewer supplies neither. The broker validates the request before redeeming the ticket and passes the typed `TerminalAttachment` through the machine stream and local socket. Only control viewers enter the PTY's focus and resize order. Both modes can send input and receive output. Desktop, browser and mobile terminals use control mode. Phone clients measure the grid before opening the socket, including on first launch. Their explicit start policy keeps stopped sessions stopped until the user chooses to start one. An existing PTY keeps its last grid even when every controller disconnects. Binary WebSocket frames map to `I`/`O` streams with 256 KiB/128 KiB output backpressure. JSON frames carry control messages.
3. **Checkpoint v1**: `outpost-vt::capture_checkpoint` emits structured metadata plus `<= 64 KiB` sanitized VT redraw chunks (`phase: 'begin' | 'data' | 'end'`), applied identically by `outpost-vt::CheckpointApplier` (Desktop) and `frontend/terminal/checkpointV1.ts` (Web `xterm.js`).
4. **Native OS Clipboards**: Pure Rust on all three OSes—`x11rb` against private `Xvfb` on Linux (zero `python3-gi`/`gtk3`), `objc2-app-kit` `NSPasteboardItemDataProvider` on macOS, and Win32 delayed-rendering `WM_RENDERFORMAT` (`CF_DIB` + `"PNG"`) on Windows.
5. **File transfers** stream session files between Axum `Body` and `MachineStream` in frames up to 64 KiB. Browser terminal drops support 512 MiB per file and retry interrupted HTTP parts. Ordinary session and Chat uploads retain their 256 MiB limit. Session and channel downloads support single byte ranges at the file store.

---

## Coding Harnesses & Chat

The coding tools implement `crates/outpost-machine/src/harnesses/mod.rs`: `claude`, `codex`, `kimi`, `deepseek`, `antigravity`, `pi`, `omp`, `opencode`, and `nex`.

- **ACP Chat (`chat-serve`)**: Native NDJSON JSON-RPC 2.0 ACP v1 host with `ChatJournal` compaction, inline images, and built-in pure-Rust adapters (`agent codex` bridging `codex app-server` ↔ ACP v1, `agent pi`, `agent deepseek`, `agent kimi`, `agent antigravity`, `agent nex`).
- **OpenCode** runs its own `opencode acp` server. A session-scoped terminal plugin reports the active session ID on each prompt and emits OSC 7501 status updates. The history reader opens OpenCode's SQLite store read-only and uses one checkpoint per session. Live replies use an insertion cursor so repeating a prompt cannot return its previous answer.
- **Cross-interface views**: `ChatTerminal` exposes a chat session in a PTY; `TerminalChat` exposes a terminal session in the chat UI.
- **Native Activity Log**: Stored in `outpost.sqlite`, queried via `/api/logs/events`, streamed live via native Axum SSE `/api/logs/stream`, and rendered natively in `frontend/logs/ActivityLog.tsx`.

---

## Verification

- **Rust workspace**: `cargo test --workspace --locked`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p outpost-desktop --features ui-tests --test workspace`, `ts-rs` binding drift check.
- **Frontend & security audit**: `npm run typecheck`, `npm run lint`, `npm run build:client`, `npm test` (including `tests/unit/no-root.test.ts`).
- **End-to-end**: `npm run test:ui` (81 Playwright Desktop E2E tests) and `npm run test:mobile` (57 Mobile E2E tests) against compiled Rust `outpost-server` and `outpost-terminal`, plus OpenRC/Systemd container tests and `desktop/all-in-one/smoke.py`.

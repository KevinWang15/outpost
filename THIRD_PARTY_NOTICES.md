# Third-party notices

Original Outpost source code and documentation are licensed under the
[MIT License](LICENSE). Third-party components retain their own licenses.

## Fonts

The application uses native system font stacks and ships no font files.

## Web Frontend Dependencies

React, Radix UI, Lucide (ISC / MIT Feather-derived icons), Boring Avatars,
TypeBox, and xterm.js are distributed under MIT/ISC licenses. Build-time
frontend packages retain the license notices supplied with their distributions
in `node_modules`.

- The Claude Code, Codex, Kimi Code, DeepSeek, Antigravity, Pi, omp, and OpenCode
  marks (`shared-data/harnessMarks.json`) include monochrome icons from
  [Lobe Icons](https://github.com/lobehub/lobe-icons) (MIT License). The marks
  themselves belong to their owners.

## Rust Runtime & Desktop Dependencies

The Codex visualization styles and browser runtime in
[`crates/outpost-machine/assets/codex`](crates/outpost-machine/assets/codex)
come from [OpenAI Codex](https://github.com/openai/codex/tree/a288a05db820a4e4fa414141f69f8c1a3902d6b4/codex-rs/tui/assets/inline_visualization).
Copyright 2025 OpenAI. See the accompanying [Apache 2.0 license](crates/outpost-machine/assets/codex/LICENSE)
and [notice](crates/outpost-machine/assets/codex/NOTICE).

Outpost's server (`outpost-server`), machine service (`outpost-terminal`), VT
engine (`outpost-vt`), protocol crate (`outpost-protocol`), and native desktop
application (`outpost-desktop` / `outpost-all-in-one`) are written in Rust:

- **HTTP / WebSocket / Async**: Tokio, Axum, Tower, Hyper, Rustls, Reqwest, and
  Tokio-Tungstenite (MIT / Apache-2.0).
- **Terminal VT & PTY**: Alacritty's `alacritty_terminal` (Apache-2.0) and
  `portable-pty` (MIT). Windows terminals include Microsoft's ConPTY and
  OpenConsole via `conpty-bin-vendored` (MIT). The Microsoft license is
  installed alongside the console host.
- **Desktop GUI**: KevinWang15's GPUI fork (Apache-2.0), `wry` (Apache-2.0 / MIT),
  and on Windows the Microsoft WebView2 SDK loader (BSD-3-Clause,
  `desktop/packaging/licenses/webview2.txt`).
- **History Search & Embeddings**:
  - [ONNX Runtime](https://github.com/microsoft/onnxruntime) (`ort`, MIT / Apache-2.0)
    and Hugging Face [`tokenizers`](https://github.com/huggingface/tokenizers) /
    [`candle`](https://github.com/huggingface/candle) (Apache-2.0).
  - [sqlite-vec](https://github.com/asg017/sqlite-vec) (MIT / Apache-2.0)
    statically linked into bundled SQLite (`rusqlite`, MIT).
  - Semantic search uses the MIT-licensed
    [multilingual-e5-small](https://huggingface.co/intfloat/multilingual-e5-small)
    model, with the pinned [Xenova ONNX conversion](https://huggingface.co/Xenova/multilingual-e5-small).
    Model weights are cached separately from conversation data.
- **Outpost Chat**:
  - The Claude Code chat adapter,
    [`claude-agent-acp`](https://github.com/agentclientprotocol/claude-agent-acp)
    (Apache License 2.0), depends on Anthropic's Claude Agent SDK, which is
    subject to Anthropic's terms. Outpost does not redistribute the Claude
    adapter or SDK; it is installed separately on the machine from its official
    release.

Packaged installers include a `licenses` directory with these notices and the
full generated Rust crate dependency index (`licenses/rust/INDEX.txt`).

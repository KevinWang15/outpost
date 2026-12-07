# Third-party notices

Original Outpost source code and documentation are licensed under the
[MIT License](LICENSE). Third-party components retain their own licenses.

The application was initialized from KevinWang15's `ts-fullstack-starter`,
generator commit `260e5a088d8abeb6dbd2289f05d224cbe9f78ff8`.

## Fonts

The application uses native system font stacks and ships no font files.

## Dependencies

React, Radix UI, Fastify, Ajv, and xterm.js are distributed under MIT
licenses. Lucide uses the ISC license and includes Feather-derived icons under
the MIT license. dotenv uses the BSD 2-Clause license. Nodemailer uses the MIT No Attribution
license. Other installed packages
retain the license notices supplied with their distributions in `node_modules`.

## Outpost Chat

- The [Agent Client Protocol SDK](https://github.com/agentclientprotocol/typescript-sdk)
  (`@agentclientprotocol/sdk`) is distributed under the Apache License 2.0.
- Outpost machine service bundles [`@agentclientprotocol/codex-acp`](https://github.com/agentclientprotocol/codex-acp)
  (Apache License 2.0), fetched at build time at the version and integrity in
  `shared/chatAgents.json`; its license is kept beside it in `machine/vendor/`.
  Codex itself is not bundled.
- The Claude Code chat adapter, [`claude-agent-acp`](https://github.com/agentclientprotocol/claude-agent-acp)
  (Apache License 2.0), depends on Anthropic's Claude Agent SDK, which is
  subject to Anthropic's terms. Outpost does not redistribute the Claude adapter
  or SDK. The adapter is installed separately on the machine from its official release.

- Session avatars are drawn by [Boring Avatars](https://github.com/boringdesigners/boring-avatars)
  (`boring-avatars`, MIT License).
- The Claude Code, Codex, Kimi Code, DeepSeek and Antigravity marks (`shared/harnessMarks.json`) are the
  monochrome icons from [Lobe Icons](https://github.com/lobehub/lobe-icons)
  (MIT License). The marks themselves belong to their owners.

## Logs

The Logs page embeds [log-viewer](https://github.com/KevinWang15/log-viewer)
(`@kevinwang15/log-viewer`, MIT License), served by the Outpost server with its
bundled web UI. It depends on Express, `ws` and `cors` (MIT Licenses).

## History search

- [Transformers.js](https://github.com/huggingface/transformers.js) is distributed
  under Apache License 2.0; [ONNX Runtime](https://github.com/microsoft/onnxruntime)
  is distributed under the MIT License.
- [sqlite-vec](https://github.com/asg017/sqlite-vec) supplies local vector search;
  its installed package retains its license notices.
- Semantic search uses the MIT-licensed
  [multilingual-e5-small](https://huggingface.co/intfloat/multilingual-e5-small)
  model, with the pinned [Xenova ONNX conversion](https://huggingface.co/Xenova/multilingual-e5-small).
  Model weights are cached separately from conversation data.

The desktop workspace uses the KevinWang15 GPUI fork and Alacritty's terminal
library (Apache-2.0), and portable-pty (MIT). Its checkpoint serializer
(`desktop/native/service/panes/serialize.rs`) is ported from xterm.js's
`@xterm/addon-serialize` (MIT); the license is in
`desktop/packaging/licenses/xterm.txt`. HTML and PDF previews use the system's
web view through wry (Apache-2.0 or MIT), and on Windows the Microsoft WebView2
SDK's loader (BSD-3-Clause, `desktop/packaging/licenses/webview2.txt`). Desktop
packages include a `licenses` directory with those licenses and the Rust
dependency notices.

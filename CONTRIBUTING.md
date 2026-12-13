# Contributing to Outpost

Each remote machine enrolls with one Outpost instance using **Connect over SSH** or
**Run setup on the machine**. Keep session operations on the same bidirectional protocol
for both methods. The machine owns the running agent, and the Outpost instance authorizes
access. Connectivity changes follow the [accepted v3 design](docs/V3.md). Component
boundaries and wire messages are documented in the [architecture reference](docs/ARCHITECTURE.md). Changes to sessions,
drivers, hooks or harness adapters keep the behaviour in [Conversation tracking](docs/CONVERSATIONS.md).

Outpost is unshipped and has one user. Keep one current implementation and
schema. Change shared contracts and callers together, reject stale inputs,
and redeploy outdated servers and machine services. Remove obsolete paths
when replacing a feature. Skip migration readers, aliases and compatibility
modes. Supported OS, browser and terminal engine differences are part of the
current platform contract.

The web home is Machines. Keep session actions attached to the machine that owns
the session. Chat has its own address and uses the same machine-owned sessions.

## Local setup

Use stable Rust, Node.js 24+, npm 11+, an OpenSSH client, and Python 3 with
[ruff](https://docs.astral.sh/ruff/) (`pipx install ruff` or `uv tool install ruff`)
for the test fixtures that stand in for coding tools.

```sh
ONNXRUNTIME_NODE_INSTALL=skip npm ci
cargo build --locked -p outpost-machine
npm run dev
```

Open http://127.0.0.1:5173. Vite forwards `/api` to the API on
`127.0.0.1:3000`. Restart `npm run dev` after changing Rust server code.
Rebuild `outpost-machine` after changing the agent host. Use `OUTPOST_DATA_DIR`
for a separate development store, and a
different one for hosted work (`OUTPOST_MODE=hosted` in `.env`). Without mail
credentials, hosted development shows verification links in the UI.

## Layout

The [Cargo workspace](Cargo.toml) shares one version and lockfile across the native products.

| Directory | Package or tool | Responsibility |
| --- | --- | --- |
| `crates/outpost-server/` | `outpost-server` | Server and session broker |
| `crates/outpost-machine/` | `outpost-machine` | Machine service and CLI, built as `outpost-terminal` |
| `crates/outpost-protocol/` | `outpost-protocol` | Wire types and validation |
| `crates/outpost-vt/` | `outpost-vt` | Terminal engine, graphics and checkpoint codec |
| `crates/outpost-client/` | `outpost-client` | Remote account API, session creation and terminal connections |
| `crates/outpost-native-ui/` | `outpost-native-ui` | Native theme and coding tool icons |
| `crates/outpost-terminal-view/` | `outpost-terminal-view` | Native viewer, drawing plan and optional GPUI painter |
| `desktop/` | `outpost-desktop` | Desktop and All-in-One |
| [`mobile/`](mobile/README.md) | `outpost-mobile` and `outpost-android` | Shared phone app, iOS and Android launchers and Mac preview |
| `frontend/` and `shared/` | React, Vite and TypeScript | Browser and web contracts |

Formatting is automatic: `npm run format` runs Prettier on TypeScript, SCSS and
JSON and ruff on the Python test fixtures; `npm run lint` and
`npm run lint:python` check it. Update Rust wire types and generated frontend bindings together.

## Checks

```sh
npm run check             # lint (incl. ruff), typecheck, build, unit and machine tests
cargo build --locked -p outpost-server -p outpost-machine  # browser fixtures
npx playwright install chromium webkit
npm run test:ui           # browser tests against a real local backend
npm run test:mobile       # browser tests on emulated phones and iPads
cargo test --locked --lib -p outpost-mobile -p outpost-client -p outpost-terminal-view --features outpost-mobile/client
```

Integration and browser tests use disposable homes with fixture coding tools
(`tests/fixtures/coding-tool-fixture.py`); they never use your real home,
SSH known hosts or provider credentials. Existing browser assertions inspect
xterm DOM text, so Playwright disables WebGL to exercise the fallback renderer.
Native GPU behavior and OS integration require checks on the supported systems.

The [CI workflow](.github/workflows/ci.yml) includes the Linux musl build and boot fixtures.
The [phone guide](mobile/README.md) covers iOS and Android builds, local development and native renderer checks.

When implementing v3 connectivity, verify SSH setup and reattachment through a bastion
with target egress blocked. Exercise outbound enrollment with inbound access blocked,
including reconnect and credential revocation. Check file transfer, image paste, ACP
approvals, channel delivery and schedules on both methods. [V3 acceptance criteria](docs/V3.md#acceptance-criteria)

## Desktop development and previews

Use Node 24, a stable Rust toolchain and the native build tools for your platform.
Run these commands from the repository root.

```sh
ONNXRUNTIME_NODE_INSTALL=skip npm ci
cargo run --locked -p outpost-desktop
```

`npm run test:desktop` exercises V3 session restore and reconnect against a
loopback fixture and runs the Rust tests. `cargo test --locked -p outpost-desktop --features ui-tests --test workspace`
opens a headless GPUI workspace, runs a real local shell and moves a live pane
to a second window. Set `OUTPOST_DESKTOP_DATA_DIR` to use a separate profile.
Set `OUTPOST_TEST_SCREENSHOTS` to an existing directory to save UI test frames.

`node desktop/scripts/package.mjs` builds an installer for the host platform
and architecture in `desktop/release`. macOS uses the system packaging
tools. Windows uses NSIS (`MAKENSIS` may point to its executable).
The desktop and phone packages inherit `workspace.package.version` from the root
`Cargo.toml`. Keep it in sync with the web package version.

## Outpost machine service

Outpost never needs or uses administrator rights on a machine. Everything it installs
or starts lives in the execution account: files under its home (`~/.outpost`,
`~/.local/bin`, `~/.config/systemd/user`), its crontab, its systemd user manager. Do not
add `sudo`, system paths, system services or package-manager installs. When a feature
needs a system package, check for it and name it for an administrator, and keep working
without it where possible. The SSH and outbound container tests run as an account
without administrator rights.

For a self-hosted release, `OUTPOST_TERMINAL_RELEASE_BASE` can point to an HTTPS
directory containing the version-matched executables and their `SHA256SUMS`.
Publish x64 and ARM64 builds for Linux, macOS and Windows. Local and SSH setup receive the
matching executable from the server. Outbound setup downloads it from the server.
Every method verifies the checksum and service version before installing.
For a bundled Apple silicon installer, set `VITE_OUTPOST_MAC_ARM64_INSTALLER` at web
build time to its public download path.

Build the machine binary with `cargo build --locked -p outpost-machine`. The
[release workflow](.github/workflows/release.yml) lists the target triples and
packages all six executables. The wire protocol version lives in
[`outpost-protocol`](crates/outpost-protocol/src/machine.rs).

[Checkpoint messages](crates/outpost-protocol/src/terminal.rs) are restored by
[the Rust VT codec](crates/outpost-vt/src/checkpoint.rs) and
[the browser adapter](frontend/terminal/checkpointV1.ts).
Any upgrade must preserve scrollback, wrapping, wide and combining characters,
alternate buffers, saved cursors, links, margins, palettes and input modes.
Apply live output only after restoring the snapshot.

## Pull requests

Keep changes focused and describe the user-visible behavior, how you validated
it, and any limitations. Add a regression test when changing machine behavior,
the terminal or node protocol, or a security boundary. Use synthetic data in
screenshots and fixtures. [Recording the README demos](scripts/readme-demo/README.md)

Report bugs through GitHub issues with reproduction steps, the commit, your
operating system and terminal app, and the coding tool version. Remove private
paths and credentials from logs first.

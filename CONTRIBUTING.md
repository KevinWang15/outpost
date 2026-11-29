# Contributing to Outpost

Each remote machine enrolls with one Outpost instance using **Connect over SSH** or
**Run setup on the machine**. Keep session operations on the same bidirectional protocol
for both methods. The machine owns the running agent, and the Outpost instance authorizes
access. Connectivity changes follow the [accepted v3 design](docs/V3.md). Component
boundaries and wire messages are documented in the [architecture reference](docs/ARCHITECTURE.md). Changes to sessions,
drivers, hooks or harness adapters keep the behaviour in [Conversation tracking](docs/CONVERSATIONS.md).

Outpost is unreleased. Keep one current implementation and schema: remove
obsolete paths when replacing a feature instead of adding migration readers,
aliases or compatibility modes. Version checks reject stale inputs; update the
shared contracts and callers together. Supported OS/browser/terminal-engine handling is
part of the current platform contract.

The web home is Machines. Keep session actions attached to the machine that owns
the session. Chat has its own address and uses the same machine-owned sessions.

## Local setup

Use Node.js 24+, npm 11+, an OpenSSH client, and Python 3 with
[ruff](https://docs.astral.sh/ruff/) (`pipx install ruff` or `uv tool install ruff`)
for the test fixtures that stand in for coding tools.

```sh
ONNXRUNTIME_NODE_INSTALL=skip npm ci
npm run build:terminal
npm run dev
```

Open http://127.0.0.1:5173. Vite forwards `/api` to the API on
`127.0.0.1:3000`, which restarts on changes to `backend/`. Changes to `machine/`
take effect after `npm run build:terminal` and installing the build on a machine. Use `OUTPOST_DATA_DIR` for a separate development store, and a
different one for hosted work (`OUTPOST_MODE=hosted` in `.env`). Without mail
credentials, hosted development shows verification links in the UI.

## Layout

| Directory | Language | Runs on |
| --- | --- | --- |
| `backend/` | TypeScript | Outpost server |
| `frontend/` | React + SCSS | Browser |
| `shared/` | TypeScript | Server, frontend and desktop contracts |
| `machine/` | TypeScript + bundled Bun | Linux machines, installed executable (Outpost machine service) |
| `desktop/` | Rust + GPUI, TypeScript session helper | Your computer (macOS, Windows) |

Code in `machine/` runs in Bun on machines and in Node in its tests: use Node's
APIs (Bun implements them), except in the terminal service's PTY handling.

Formatting is automatic: `npm run format` runs Prettier on TypeScript, SCSS and
JSON and ruff on the Python test fixtures; `npm run lint` and
`npm run lint:python` check it. Contracts between the server and the machine
are tested in `tests/unit/contracts.test.ts`; extend it when you add one.

## Checks

```sh
npm run check             # lint (incl. ruff), typecheck, build, unit and machine tests
npm run test:integration  # persistent PTYs; the SSH test also needs Docker
npx playwright install chromium webkit
npm run test:ui           # browser tests against a real local backend
npm run test:mobile       # Android Chromium, iPhone WebKit and iPad WebKit
```

Integration and browser tests use disposable homes with fixture coding tools
(`tests/fixtures/coding-tool-fixture.py`); they never use your real home,
SSH known hosts or provider credentials. Existing browser assertions inspect
xterm DOM text, so Playwright disables WebGL to exercise the fallback renderer.
Native GPU behavior and OS integration require checks on the supported systems.

On Linux, build the musl binary with `npm run build:terminal -- x64-musl` and the boot fixtures with `docker build -t outpost-openrc-test -f tests/fixtures/OpenRC.Dockerfile tests/fixtures` and `docker build -t outpost-systemd-test -f tests/fixtures/Systemd.Dockerfile tests/fixtures`. Set `OUTPOST_OPENRC_TEST_IMAGE=outpost-openrc-test` and `OUTPOST_SYSTEMD_TEST_IMAGE=outpost-systemd-test` when running the integration suite to verify outbound setup by an account without administrator rights, boot-time reconnection from its crontab or systemd user service, and their removal. The systemd fixture runs privileged, with host networking and SSH on port 2222.

When implementing v3 connectivity, verify SSH setup and reattachment through a bastion
with target egress blocked. Exercise outbound enrollment with inbound access blocked,
including reconnect and credential revocation. Check file transfer, image paste, ACP
approvals, channel delivery and schedules on both methods. [V3 acceptance criteria](docs/V3.md#acceptance-criteria)

## Desktop development and previews

Use Node 24, a stable Rust toolchain and the native build tools for your platform.
Run these commands from the repository root.

```sh
ONNXRUNTIME_NODE_INSTALL=skip npm ci
npm --prefix desktop ci
npm --prefix desktop run dev
```

`npm run test:desktop` exercises V3 session restore and reconnect against a
loopback fixture and runs the Rust tests. `npm --prefix desktop run test:ui`
opens a headless GPUI workspace, runs a real local shell and moves a live pane
to a second window. Set `OUTPOST_DESKTOP_DATA_DIR` to use a separate profile.
Set `OUTPOST_TEST_SCREENSHOTS` to an existing directory to save UI test frames.

`npm --prefix desktop run package` builds an installer for the host platform
and architecture in `desktop/release`. Use an official Node distribution so its
runtime and license can be packaged together. macOS uses the system packaging
tools. Windows uses NSIS (`MAKENSIS` may point to its executable).
The desktop workflow builds Apple silicon, Intel Mac and Windows x64 on
separate runners. Bump the desktop package and Cargo versions together before
publishing a new release.

## Outpost machine service

Outpost never needs or uses administrator rights on a machine. Everything it installs
or starts lives in the execution account: files under its home (`~/.outpost`,
`~/.local/bin`, `~/.config/systemd/user`), its crontab, its systemd user manager. Do not
add `sudo`, system paths, system services or package-manager installs. When a feature
needs a system package, check for it and name it for an administrator, and keep working
without it where possible. The SSH and outbound container tests run as an account
without administrator rights.

For a self-hosted release, `OUTPOST_TERMINAL_RELEASE_BASE` can point to an HTTPS
directory containing the four version-matched Linux executables and their `SHA256SUMS`.
The Outpost instance supplies the matching executable and checksum
over SSH, or the operator’s outbound setup command fetches the installer from Outpost.
Both methods must verify the checksum and service version before installation.
For a bundled Apple silicon installer, set `VITE_OUTPOST_MAC_ARM64_INSTALLER` at web
build time to its public download path.

Build the machine binary with `npm run build:terminal`; integration and browser tests use
it too, since each simulated machine is its own account with its own `~/.outpost`. Use
`npm run build:terminal -- arm64-glibc` (or `x64-musl`, `arm64-musl`) for other
targets. The build pins Bun; the resulting executable embeds its runtime.

The **Outpost machine service** workflow is manual and builds all four assets. Enable
**publish** to create `terminal-v<version>` with checksums. Bump the version in
`shared/terminalService.ts` for every release; never overwrite an existing
release. The **CI** dispatcher also runs it (`suite=terminal`,
`publish_preview=true`) from branches where GitHub has not registered it. This
release is separate from desktop installers.

`shared/terminalState.ts` defines checkpoint wire types, while
`shared/terminalCheckpoint.ts` is the sole adapter to xterm internals. Keep the
headless and browser buffer layouts aligned, and bump its schema/protocol when
they change. Checkpoint restoration transfers cells and modes without replaying
escape sequences. Any upgrade must preserve scrollback, wrapping, wide/combined
characters, alternate buffers, saved cursors, links, margins, palettes and input
modes, and keep live output ordered after the snapshot.

## Pull requests

Keep changes focused and describe the user-visible behavior, how you validated
it, and any limitations. Add a regression test when changing machine behavior,
the terminal or node protocol, or a security boundary. Use synthetic data in
screenshots (`npm run docs:capture`) and fixtures.

Report bugs through GitHub issues with reproduction steps, the commit, your
operating system and terminal app, and the coding tool version. Remove private
paths and credentials from logs first.

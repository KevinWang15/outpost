# Outpost Gateway test plan

Use the [development setup](GATEWAY.md#running-the-development-build) with disposable accounts, separate server directories and the [CLI](../tests/fixtures/coding-tool-fixture.py) and [ACP](../tests/fixtures/acp-agent-fixture.py) fixtures. Keep a direct control window open to the same server and account. Use synthetic histories, credentials and file contents.

## Automated checks

Build the client first. The admin player is embedded in the server binary.

```sh
npm run typecheck
npm test
npm run build:client
cargo build --locked -p outpost-server -p outpost-machine
cargo test --locked -p outpost-server
npx playwright test
```

For a focused rerun after rebuilding the server, run the following.

```sh
cargo test --locked -p outpost-server --lib gateway::
cargo test --locked -p outpost-client -p outpost-desktop -p outpost-mobile --features outpost-mobile/ui --lib
cargo test --locked -p outpost-server --test gateway_audit
npx playwright test tests/browser/gateway.spec.ts tests/browser/gateway-admin.spec.ts
```

| Coverage | What the checks establish |
| --- | --- |
| [Native clients](../crates/outpost-client/src/panes/tests.rs) | Reconnect the native socket with the same selection and a fresh resume token. Keep login secrets out of links. Check [Desktop](../desktop/native/service/accounts/tests.rs) with duplicate session IDs and an offline server. Restore the selected [mobile server](../mobile/src/ui/login.rs) with one saved credential. |
| [Paired browser](../tests/browser/gateway-admin.spec.ts) | Pair a real server over pinned TLS. Approve a native login, exchange its code, check server selection, version admission, audit and revocation. Compare the same machine on both origins. Use the normal Connect popup, a live PTY and the admin player. Create a session while following live logs, round-trip a 12 MiB file, check preview isolation, start Chat and download a published file. Check the audit database for excluded payloads. |
| [Server selection and access](../tests/browser/gateway.spec.ts) | Exercise both audit policies, password setup, pairing review, phone width, Chinese search, offline retry and stale policy refresh. Switch between servers with identical machine and session IDs. Drop a wake probe and verify reconnect cannot replay input. |
| [Gateway and tunnel](../crates/outpost-server/src/gateway/tests.rs) | Check single-use tokens, independent credentials, TLS names and pins, versions, password changes, revocation, two local histories and hosted account isolation. Hold one HTTP/2 body unread while transferring 16 MiB and exchanging 64 WebSocket messages. Simulate a silent network partition and verify reconnection. |
| [Grant scope](../crates/outpost-server/src/signed.rs) | Rejection on another login, pairing or direct route preserves the legitimate single-use launch. Resumes stay scoped to the original login. |
| [Recording](../crates/outpost-server/src/gateway/audit.rs) | Hold independent SQLite writes before dispatch, response release, terminal attachment, display and input. Inject a failed frame insert. Check committed sequence, byte counts, cancellation and rollback. |
| [Admin console](../tests/browser/gateway-admin.spec.ts) | Check login, policy changes and restart banner. Combine text, account, server, event, outcome and UTC filters across pages. Jump to first, last and numbered pages, change page size and append an event while paging. Find an older recording by metadata and verify its contents stay out of ordinary search. Replay, rewind and close. Lock the UI and check browser storage. |
| [Deep search](../crates/outpost-server/src/gateway/audit/deep.rs) | Match overlapping phrases and Chinese characters across ANSI changes, frames and database batches. Exclude control payloads. Page through hits and pause replay before a same-frame erase and before opening scrollback scrolls away. Check cancellation, incomplete recordings, frame boundaries on growing recordings and clearing results on lock. |
| [Journal reader](../crates/outpost-server/tests/gateway_audit.rs) | Page through a journal with gaps and an interrupted request. Preserve the original file byte for byte. |

## Manual verification before rollout

Run the same browser build directly, with auditing off and with auditing required. Repeat on a hosted server with two users. Include an installation without any pairing. The following checks complement the automated suite.

### Native clients

1. Enter the public Gateway address on Windows, macOS, Linux, Android and iOS. Verify that cancelling browser approval leaves no saved login. Approve a login with two paired servers and check that both names appear without re-entering the address. Check a direct account alongside them.
2. Start a terminal on each server. Verify live activity, input, restore, file transfers, session creation and the Desktop browser handoff. Confirm the replay contains output from the correct terminal when recording is required. Repeat with recording off.
3. Disconnect one server, refresh, and use the other. Remove a pairing and refresh again. Confirm that its sessions disappear. Pair another server, review the policy, then restart the Gateway and check that a stale revision cannot be used. Sign out and verify that the Gateway rejects the app token and closes active streams.

### Pairing and access

1. Sign in with a temporary password, replace it, copy a token and open a chosen Outpost server. Check the owner, address and full-access disclosure. Cancel and verify that no server appeared. Confirm a fresh token. Verify old preview tokens and saved bindings cannot authorize the broader access.
2. Pair two servers to one account. Use distinct content under matching machine and session IDs. Open both in separate tabs. Try deep links, reloads, terminal popups, pending TODO saves and switching during a search. Check that each operation stays on its original server and that no cache crosses accounts.
3. Test a wrong hostname, unknown CA, mismatched pin, overlapping pins, certificate expiry and a silent disconnect. Remove a server during an active session. Its old link and reconnect credential must stop working. Confirm the direct client still works.
4. Set the minimum to a release above the paired server, then above a stale browser build. Verify the component indicated by the error and the release in operator logs. Test a prerelease, build metadata, malformed values and `none`. Restart, acknowledge the new revision in one tab and retry a stale request from another. Never replay the original mutation automatically.
5. Exercise local and hosted sign-in, account changes, machine setup, private admin and pairing endpoints directly. Verify that they cannot be reached through the paired server router. Outbound machine installation commands must address the paired server's machine listener.

### Direct and Gateway access

- Compare the URL, machine details, Software, Proxies, Providers, session actions, launch settings, status and navigation. Add, edit, start, stop and remove a disposable session. Verify effects from the direct client.
- Run `outpost new` and `outpost attach` on an enrolled machine. Verify that the browser and Desktop open the requested session on the selected server through the Gateway, even when Desktop also has a direct login.
- Exercise Chat prompts, approvals, file publishing, schedules, session TODOs and webhooks. Follow activity and installation streams during a download. Verify incremental updates and cancellation on tab close or revocation.
- Run Chinese and English searches over a frozen corpus on two machines. Compare keyword, substring, semantic and mixed results, context paging and long messages. Verify the Gateway directory has no history index or model. Exercise agent-side MCP search with the Gateway stopped.
- Upload, preview, cancel and download files over HTTP, terminal and Chat. Test empty files, current limits, one byte over, signed link expiry and slow recipients. Check the HTTPS ingress for buffering, length limits and timeout settings.
- With a released 1.1.0 machine service, drop an empty file and a file above 256 MiB. Verify each transfers through the attached terminal and pastes one path. With a current machine, verify the browser uses HTTP.
- Break the tunnel during an HTTP terminal drop and lose the final acknowledgement separately. Verify one file, matching SHA-256 and no paste into a replacement terminal. Reject offset gaps and attempts to continue an upload from another login. Resume an interrupted MCP download with `Range` and `If-Range`, verify the reassembled hash and check full responses for stale validators.
- Measure terminal echo latency while idle and during transfers in both directions. Compare throughput on a saturated link and on an uncapped link at the same round-trip time with recording enabled.
- Confirm a direct installation without pairing makes no Gateway connection and retains the ordinary web, Desktop and machine workflows.

### Audit and playback

1. With auditing required, attach to a synthetic terminal. Send a hidden input marker, an echoed marker, split ANSI, Chinese text and emoji. Resize, clear, transfer files, reconnect and close. Check the initial geometry, checkpoint and all subsequent display bytes in order. Hidden input contributes timing and byte counts only. Echoed text stays visible in replay. Each attachment gets a separate recording.
2. Hold a transaction before forwarding and during a display batch. No affected traffic may cross its recording boundary. Revoke access during the wait. Inject storage failure before a request and during live output. Verify response headers or frames stay blocked, active streams end and fresh remote access remains blocked after storage recovery until restart. Confirm direct work and sign-out remain available.
3. Interrupt a session during a write and during finalization. Inspect the committed prefix, uncertain operations and missing close events. Test disk exhaustion and power loss on the intended storage volume separately. A committed response does not prove delivery to the client.
4. Verify ordinary logs, ingress logs and audit metadata omit cookies, signed URLs, private filenames, search terms, hidden input and Chat text. Check the documented exception for material rendered by a remote terminal. Verify employee routes cannot read or change the archive.
5. Verify the admin listener refuses every address except `127.0.0.1`, including wildcards and IPv6. Check token rotation, stale edits, unsafe file permissions and a missing journal. Save a policy change and verify the running policy remains in force until restart. With auditing off, repeat the workflow and compare the retained archive byte for byte.
6. Unpair a server after a recording. Search by its original name in the audit log and Deep search. Verify that both find the recording, its server ID is unchanged and replay still works.

### Load and recovery

Run eight terminals, two maximum-size transfers, a slow history search and two event feeds together for 30 minutes. Compare direct, off and required modes under the same network delay. Measure keyboard-to-echo latency, journal sync latency, resident memory, throughput, archive growth and cancellation time. Pause one consumer and check the remaining terminals. Repeat at ten times the transferred volume. Queued data and memory must remain bounded and handles must return to idle after disconnect.

Record the builds, operating systems, network path, policy, measured results and untested cases. Investigate any data from the wrong server or account, dropped output, duplicate input, uncommitted forwarding, recording gap or direct-client regression before release.

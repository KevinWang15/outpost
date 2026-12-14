# Outpost Gateway test plan

**Proposed acceptance tests · 14 December 2026**

Companion to the [Gateway architecture](GATEWAY.md). These are tests to build and run during implementation. No Gateway test has run yet.

## Start with the employee journey

Run the following twice with a fresh workstation, once with recording off and once with recording required. Keep the same clients and change only the administrator's policy. The employee gets the normal all-in-one installer and company instructions.

1. **Install.** Open the all-in-one application and create a session locally. Add a second machine. Put unique Chinese and English messages in both histories. Verify cross-machine search. Confirm there is no Gateway prompt or network traffic.
2. **Connect.** Use the company link from the work computer. Match the code in the local and company pages. Read the recording notice, cancel, then verify nothing was enrolled. Repeat with a fresh request and approve. Confirm exactly one workstation appears connected, with the expected address and policy. No certificate handling by the employee is required on a managed installation.
3. **Connect from outside.** Use a separate network with access only to the public Gateway address. Test the web app in a fresh browser and add that address to the same version-reporting Desktop, iOS and Android builds used for normal servers. Complete sign-in and app approval. Open the original session, type, resize, switch viewers, disconnect and resume. Verify the same session and conversation IDs on the workstation.
4. **Check the boundary.** Run a task after disconnecting all remote viewers. Direct Desktop still works. Reconnect, observe the new checkpoint, close Desktop and verify remote access survives while the server runs. Sleep the workstation, verify the offline state, then wake it. After reboot, reopen Outpost and confirm automatic reconnection without re-enrollment.
5. **Review evidence.** With recording off, no session archive exists. With recording required, replay each remote connection, including initial scrollback. Detached activity appears only where a later checkpoint exposes it. A session never viewed remotely has no recording. Removing the workstation ends remote access and leaves its local sessions and history intact.

## Test environment

- Run an isolated Gateway, temporary test CA, two accounts and two personal servers in separate data directories. Assign both workstations identical synthetic target and session IDs to catch routing based on IDs alone. Use distinct content markers per account. Add a second client for the same account.
- Simulate a public network and two private networks with outbound-only access from each workstation. Verify clients cannot reach either personal listener. Include a trusted public TLS endpoint and a separately pinned tunnel endpoint. Record traffic at the application boundaries with test-only observers.
- Use [coding tool](../tests/fixtures/coding-tool-fixture.py) and [ACP fixtures](../tests/fixtures/acp-agent-fixture.py) with controlled replies. Use synthetic history, files, secrets and clipboard images. No employee data or paid model calls are necessary.
- Run the personal server on Windows with WSL, macOS and Linux. Exercise SSH and outbound targets. Run browser tests on Chromium and WebKit, and test one physical iPhone and Android phone on an external network. Use the development mobile builds without publishing them.

## Identity, enrollment and isolation

| ID | Exercise | Required result |
| --- | --- | --- |
| E1 | Open the setup link, refresh, prefetch, or supply a URL-selected trust profile. Attempt enrollment from another web origin. | GET is inert. Only explicit local approval with valid origin, CSRF protection and a trusted profile can start registration. |
| E2 | Swap codes, accounts, computers or certificate requests. Retry a consumed code. Cancel, expire or race two approvals. Change the policy mid-flow. | No wrong binding or silent replacement. At most one certificate is issued for the approved key and policy. A stale notice requires fresh review. |
| E3 | Present the right pin with a wrong name, invalid chain, expired certificate or invalid purpose. Present a valid certificate with the wrong pin. Try a redirect or an untrusted bootstrap endpoint. | Both enrollment and tunnel setup reject the peer before sending private application data. No unpinned retry. Local use continues. |
| E4 | Omit the workstation certificate, claim a different binding with a valid certificate, renew, rotate pins with overlap, retire the original key and revoke a live certificate. | Each certificate authorizes only its own binding. A new key works after provisioning. A retired key fails. Revocation closes the tunnel and its streams. |
| E5 | Run simultaneous first logins, bad PKCE proofs, browser cancellation, expired codes, sign-out, password changes and revoked saved logins. | Preserve current auth behavior. No workspace data before successful login and binding checks. Invalidated logins lose HTTP, WebSocket and event access. |
| E6 | Exchange grants, history cursors, file links, cookies, app tokens and target IDs between the two accounts. Reassign a workstation. Race an old and a new tunnel. | No cross-account response or action. Reject old generations, even with matching resource IDs. Never route based on a client-supplied workstation header. |

## Version enforcement

Repeat these cases with recording off and required. Use controlled builds with distinct release identifiers and the same supported terminal format. Keep an older client without the new headers for compatibility checks.

| ID | Exercise | Required result |
| --- | --- | --- |
| V1 | Connect a workstation, browser, Desktop and both phones at different versions. Disconnect one. Preview a proposed floor as an operator and try as a workspace owner. | Accurate per-component versions, identity, active or last-seen status, affected accounts and reasons. Only operators can inspect the deployment inventory or set the floor. |
| V2 | Test a `1.0.12` minimum with `1.0.9`, `1.0.12-rc.1`, `1.0.12`, `1.0.12+build.5`, `1.0.13` and `1.1.0`. Repeat with `none`. Supply empty, missing, oversized, malformed and conflicting reports. | Only the first two valid versions fail the minimum. All six pass with `none`. Both settings reject invalid reports and incompatible tunnel capabilities. |
| V3 | Pair an outdated workstation with a current phone, then reverse the versions. Open a current browser and a stale tab with the same cookie. Try a saved native credential and direct socket reconnect. | A blocked workstation serves no remote workspace. A blocked client cannot inherit access from a different client. The phone distinguishes an old workstation from an offline one and identifies which component needs updating. |
| V4 | Raise the minimum during active HTTP, event, terminal, Chat and file transfers. Race an old grant and a buffered frame against cutover. Restart with a missing or damaged policy. | Preview matches enforcement. No release under stale authorization after cutover. Old streams close and old grants fail. Restart cannot silently lower the floor. Direct local work continues. |
| V5 | Update the blocked client or server, retry and inspect connected versions. Test a pre-feature client against Gateway, local and hosted servers. | A fresh handshake restores the same workspace without reindexing. A legacy client gets an actionable refusal at Gateway. Ordinary deployments retain their pre-existing compatibility rules. |

## Audit policy and failure tests

**The key assertion is observable ordering.** Give each synthetic operation a unique correlation ID. Independently trace when the journal reports a successful durable sync and when bytes first reach the opposite side. For every protected operation in required mode, the corresponding evidence must be durable before it can cross the Gateway. Compare each stream's sequence and byte ranges. Do not use the journal itself as proof that forwarding waited.

| ID | Exercise | Required result |
| --- | --- | --- |
| A1 | Start Gateway with `off`, an absent archive and no recording permissions. | Remote use works. Authentication, isolation and route restrictions still apply. No recording content, temporary spool or payload logs appear. |
| A2 | Try to change required recording from a web or app account, employee-owned configuration, a connector, a request flag, an old grant or a previous login. Test missing, unreadable and unrecognized Gateway policy. | No employee path changes policy. Invalid policy prevents workspace access. No default to off. |
| A3 | Change off to required while a terminal, Chat, file download and history request are live. Use existing app tokens and try reconnecting. Decline, then acknowledge. Reverse the policy as an administrator. | Old connections stop before cutover. No bypass through resume. Declining denies remote use. New connections follow the active policy. Earlier evidence survives both transitions. |
| A4 | Hold the first sync before `start=1`, inbound input, output, initial restore, Chat send, history response and file chunk. Hold it in the middle of a batch too. | No corresponding launch, delivery or data crosses while held. Once released, only the committed prefix passes, in order. A stalled stream cannot grow memory without bound. |
| A5 | Inject disk full, a short write, permission loss, failure to sync, writer death and lost or delayed receipts. Test before attach and mid-stream. | Fail closed on every affected operation. Stop affected remote streams and new admissions, alert the operator, preserve direct Desktop and keep logout and revocation available. |
| A6 | Crash before sync, after sync but before forward, after forwarding and during finalization. Recover a torn last record. Revoke a login during a stalled sync. | Committed records survive. Incomplete sessions and uncertain actions are distinguishable. No automatic resubmission or post-revocation release. Recovery requires a healthy journal and new attachment. |
| A7 | Put synthetic login secrets, hidden keystrokes, search terms and distinctive file bytes through every relevant path. Include a secret visibly echoed by the terminal. | Plain credentials and excluded bodies stay out of ordinary logs and audit metadata. The visible echo is present in protected replay. Employees cannot read, alter, disable or delete the archive through Outpost. |

## Traffic and client compatibility

The baseline at `2ff6770` has 94 explicit route patterns across eight [router modules](../crates/outpost-server/src/routes/mod.rs). Include the frontend fallback, implicit HEAD handling, the three history POST helpers and the new Gateway routes. Count the [terminal messages](../crates/outpost-protocol/src/terminal.rs) and [Chat messages](../crates/outpost-protocol/src/chat.rs) separately. Every route and method, WebSocket direction, nested operation and binary frame type needs an explicit owner, authorization rule, audit disposition and test. Generate the inventory from actual registrations during implementation. A new unclassified operation fails CI. Exercise unknown operations and malformed messages with both policies.

| ID | Exercise | Required result |
| --- | --- | --- |
| C1 | Browser, Desktop and phones use one public origin. Exercise deep links, browser approval, public asset paths, authorization expiry and error responses. | No connector address, loopback URL, private credential, local-account substitution or client-specific fork. Only Gateway-approved web assets run on the public origin. |
| C2 | Compare direct and remote terminal traces with split UTF-8, Chinese, ANSI, alternate screen, resize, focus, clear, inline images, multi-part restore and simultaneous viewers. | Per-viewer output matches the bytes released by the Gateway. Replay produces the same text, grid, cursor and geometry at checkpoints. Excluded media is marked. Playback cannot trigger clipboard or link actions. |
| C3 | Test attach, start, activation, resume, sleep, dropped connections, stale acknowledgements and disconnect during a send. | Launch is single-use. Resume stays scoped to the same active login. Reconnect never restarts a stopped process or duplicates input. Each attachment has its own recording in required mode. |
| C4 | Exercise Chat, scheduling, approvals, TODOs, file grants, session edits, authenticated settings and all blocked routes. | Allowed paths carry the correct identity and audit evidence. Unsupported actions fail explicitly. No secondary control path bypasses the policy. |
| C5 | Compare web keyword, exact, semantic and mixed search, context paging and long messages across two machines. Exercise Chinese and cross-language cases with a fixed model. Exercise the originating machine's MCP search separately. | Same accessible results and surrounding context on a frozen corpus. No machine added to the Gateway, no central history database or embeddings. Agent-side MCP still works with the Gateway stopped. |
| C6 | Upload, preview, cancel and download via HTTP, terminal and Chat. Test empty files, current limits, one byte over, signed link expiry, slow recipients and interrupted commits. | Allowed files match SHA-256 end to end. Existing size and credit limits apply. No accidental message-rate disconnect, whole-file buffering or duplicate commit. |
| C7 | Hold Desktop activity, log and installation event feeds open while transferring files. Revoke one login and reconnect the other. | Incremental delivery, bounded queues and timely cancellation. A revoked stream cannot resume under another identity. |

## Load and regression gates

Use the same client build, synthetic workload and hardware for direct access and both Gateway policies. Publish measurements per path. The following numbers are **proposed pilot targets** to validate during the prototype.

- **Interactive load.** Run eight terminals, two concurrent maximum-size transfers, a slow history search and two event feeds for 30 minutes. With fixed network delay and a local SSD, target p95 keyboard-to-echo overhead below 50 ms for required versus off. Investigate any stalled terminal, dropped byte or duplicate input regardless of percentile.
- **Resource bounds.** Track per-stream and per-workstation queued bytes, resident memory, journal sync latency, archive growth, cancellation time and open handles. Repeat at ten times the streamed volume by repeating legal transfers. Stay within documented queue limits. No growth proportional to cumulative bytes. Return to idle after disconnect.
- **Ordinary installations.** Run the same local and hosted regression suites on the baseline and candidate with no Gateway profile. Check startup, loopback protection, enrollment, account login, supported machine connections, terminal, Chat, RAG, MCP and installer behavior. Compare listening sockets, outbound requests, data files, UI and settings. No new network activity, onboarding or mandatory dependency on Gateway infrastructure.

Extend [server integration tests](../crates/outpost-server/tests/phase5_integration.rs), [history and Chat tests](../crates/outpost-server/tests/phase6_integration.rs), [browser recovery](../tests/browser/recovery.spec.ts), [history UI](../tests/browser/history.spec.ts) and the [bundled installer smoke test](../desktop/all-in-one/smoke.py). Follow the [existing CI checks](../.github/workflows/ci.yml) and [mobile test instructions](../mobile/README.md). Record known baseline failures separately and do not weaken assertions to obtain a green run.

**Release decision.** Collect the route inventory, build IDs, client and OS matrix, policy revisions, redacted traces, replay comparisons, failure-injection outcomes and latency and memory measurements. Block rollout on any policy bypass, uncommitted forwarding, wrong-workspace data, silent recording gap, broken supported client flow or new regression in ordinary local or hosted mode. Mark untested paths as unverified.

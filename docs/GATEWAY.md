# Outpost Gateway

**Engineering proposal · 14 December 2026 · baseline `2ff6770`**

For design review. No Gateway feature or configuration described here has shipped. See the [test plan](GATEWAY-TEST-PLAN.md) for acceptance criteria.

## What the employee does

1. **Download and open Outpost All-in-One** on the work computer. Choose **Add local server** if prompted. This starts or reuses the personal server. Local Desktop, machine setup and cross-machine history search are available immediately.
2. **Connect this computer to the company Gateway.** Follow the company's setup link on that computer, sign in, match the computer and pairing code, and review the Gateway's recording notice. Choose **Connect this computer** or **Cancel**. After approval, the personal server registers itself and shows **Connected** with the company address and policy. There is no employee recording switch.
3. **Sign in from anywhere the company permits.** Open `https://outpost.company.example` on the public internet or add that same address to Outpost Desktop, iOS or Android. Sign in with the same account. The existing workspace appears, including its local, WSL, SSH and outbound machines. Only the Gateway needs a public address.

The work computer must be awake and its server running. Closing Desktop leaves the [bundled server](../desktop/all-in-one/README.md) running. After a reboot, open Outpost again. A registered server reconnects automatically when it starts. While it is offline, show **Work computer offline** and offer retry. Never substitute an empty hosted workspace.

### What employees see before connecting

Display the verified company address, account, computer, matching code, recording policy, retention period and who can review recordings. The following wording is proposed for the two states.

> **Remote recording required**
>
> Your company records the terminal screen and output sent to remote viewers, including earlier scrollback shown on connection. It also records remote actions and file transfer details. Local work can appear if a remote viewer sees it. To decline, cancel remote access. You can continue using Desktop locally.

> **Remote recording off**
>
> Your company Gateway handles remote traffic and can see its contents. Outpost Gateway does not retain session recordings in this mode.

Show the current state again at web sign-in and app approval. On a change to required recording, block previously connected accounts from remote workspace access until the employee acknowledges the new notice on the Gateway. Acknowledgement is bound to account, workstation and policy revision. A refusal leaves remote access unavailable. It cannot change the administrator's policy. Saved app tokens cannot bypass review. A persistent indicator inside already shipped native clients is outside this proposal.

## The decision

Add **one optional company service**. Employees keep the all-in-one installation and its cross-machine search. The company runs the Gateway at one HTTPS address. A browser, Desktop, iPhone or Android phone connects to that address like any other hosted Outpost server. The Gateway authenticates each person and routes requests to that person's workstation.

~~~text
 Browser    Desktop away from work    iOS    Android
    └───────────────┴──────────────────┴───────┘
                       HTTPS / WSS
                            │
               Company Outpost Gateway
          login · routing · optional recording ───► protected audit volume
                            │
             pinned, mutually authenticated TLS
             connection initiated by workstation
                            │
 Local Desktop ───► Personal Outpost server
                     sessions · history · RAG
                            │
                   local · WSL · SSH · outbound
~~~

The path determines whether access is remote. Desktop at the Gateway address is remote. Desktop using its own server to work on an SSH machine is direct. If both views are open, the recording includes whatever the remote viewer receives, including a change made locally. It does not independently capture the local viewer.

| Entry path | Recording policy | Effect of unavailable audit storage |
| --- | --- | --- |
| Direct workstation access | Existing behavior | None |
| Gateway with audit off | Authenticate and authorize every operation. Keep no session recording. | None |
| Gateway with audit required | Commit the specified evidence before forwarding each operation. | Deny new workspace access and stop affected remote streams. Direct use continues. |

**Only the Gateway administrator controls auditing.** Employees can disconnect. They cannot request an unrecorded Gateway connection when recording is required. The guarantee covers traffic through this service. It assumes the company controls external access to the workstation and employees use the approved route. Independent remote-access software is outside this boundary.

## Keep the normal installation unchanged

Use a separate startup branch in [the server entry point](../crates/outpost-server/src/main.rs) for a proposed `OUTPOST_MODE=gateway`. Keep this distinction private to the server. Leave the public deployment values alone. The [web auth gate](../frontend/auth/AuthGate.tsx) accepts `local` and `hosted`, and [native clients](../crates/outpost-client/src/auth.rs) require a server origin without a path. Gateway presents the hosted contract at the root of a single HTTPS origin.

| Component | Responsibility |
| --- | --- |
| Gateway | Serve trusted web assets, hosted account and app login, workstation bindings, remote grants, routing, traffic policy and optional durable audit. |
| Personal server | Own all targets, sessions, credentials for machines, files, Chat state, history, model and embeddings. Run one outbound connector only when explicitly provisioned. |
| Machine service | Continue running terminals, ACP hosts and MCP tools as today. A machine enrolled through a personal server stays there. |
| Clients | Use existing URLs, cookies, browser approval, app tokens and streaming formats. Official builds add version reporting and a clear upgrade message. One client build must work against all three server modes. |

Do not construct the full [workspace application state](../crates/outpost-server/src/app.rs) at the Gateway. It starts machinery for local targets, history, jobs and sessions. Extract only the shared hosted authentication, request guards and static asset handling needed by both routers. Keep the audit store separate from ordinary activity logs, RAG, exports and webhooks.

An unprovisioned installation starts no connector, opens no extra port, performs no Gateway discovery or DNS lookup and creates no audit files. It needs no new account, setup step or enrollment prompt. Keep the company setup page outside the in-app guide, onboarding and ordinary installation flow.

## One login, one workstation

### Registration happens once on the work computer

An operator authorizes the employee's existing verified account to register one workstation. Use hosted accounts initially. Public signup alone never grants access. SSO can come later.

1. IT supplies a **non-secret connection profile** containing the public origin, tunnel endpoint and current and next public-key pins. Prefer managed delivery so the employee only needs the setup link. For unmanaged computers, let the employee select the profile supplied through a trusted company channel in the same setup step. A URL, QR code or first network response cannot install its own trust anchors.
2. The link opens a quiet local setup page on the bundled server at `http://127.0.0.1:6620/gateway/connect`. Keep it out of ordinary navigation. A GET only displays the page. Require explicit local confirmation and the normal local origin and CSRF checks. No private key, bearer token or pairing secret travels in the link.
3. The personal server generates its own key locally. Over pinned HTTPS it submits a certificate request with proof of key possession. The Gateway returns an expiring public comparison code and a separate high-entropy polling secret. The connector holds the latter in memory. Use the [device authorization interaction](https://www.rfc-editor.org/rfc/rfc8628.html#section-3) as the model. Rate-limit creation, code entry and polling. Only the narrow registration endpoints accept a workstation without a client certificate.
4. The browser opens the profile's company origin. After login, the employee verifies the code and computer and reviews the current policy. The final local confirmation names the same company, account and computer. Bind the approved key, request, account ID, workstation ID and policy revision atomically. Cancel, mismatch, expiry, policy change or reuse invalidates the pending request. No workspace traffic is permitted yet.
5. The connector redeems the approved request once over the pinned channel and receives a client certificate for its key. Use a configured issuer at the Gateway. Save the key only in protected, per-user storage. Open the outbound tunnel and confirm the live binding before reporting success. Renew through the authenticated channel. An expired or revoked certificate requires fresh authorization.

Provide **Disconnect** and **Remove this computer** on the provisioning page. Disconnect stops remote access. Removal revokes the binding, ends active streams and invalidates outstanding grants. An offline Gateway cannot confirm removal. Show it as pending, keep the connector stopped and offer revocation on the Gateway. Never replace an existing workstation silently. Reassignment requires revocation of the old binding and new approval.

### Sign-in for each remote client

The employee uses the existing hosted web login or the [native browser approval and PKCE flow](../crates/outpost-server/src/routes/desktop.rs). The Gateway handles the entire exchange, including requests made before the account is known. Public credentials terminate there.

The Gateway resolves the authenticated login to its binding. It gives the workstation a request-scoped identity on the authenticated tunnel. The connector validates the binding and invokes the existing workspace operations as the local owner. Preserve the remote actor and login separately for permissions, cancellation and auditing.

The response uses the public origin and Gateway account. The Gateway owns public terminal launch, resume and activation grants, Chat file grants and signed download links. Translate these at typed boundaries into private workstation operations. Never expose a workstation token, private URL or local login to a remote client.

Bind grants to the login, workstation, resource, permitted action, expiry and binding generation. Preserve [single-use launch and reusable resume semantics](../crates/outpost-server/src/signed.rs). A socket can arrive with only its launch token. Validate it before choosing the tunnel. Recheck live authorization and current audit policy on every attach, resume and activation. Logout, expiry, revocation and reassignment must cancel affected HTTP streams, event feeds and sockets. Reassignment invalidates old grants even if both workstations use the same target and session IDs.

### The authenticated tunnel

Use a dedicated Gateway tunnel listener. The workstation dials out through WSS. It never opens a public listener or exposes the bundled loopback port. The public client address can use ordinary enterprise HTTPS infrastructure. The tunnel connection must terminate at the intended Gateway, using TLS passthrough if a network load balancer sits in front.

- **Authenticate the Gateway.** Require TLS 1.3, normal certificate chain, validity and [server name verification](https://www.rfc-editor.org/rfc/rfc9525.html), plus a match against an operator-provisioned SHA-256 pin of the leaf certificate's DER SubjectPublicKeyInfo. Reject failures before sending enrollment or workspace data. No first-use learning, redirects or fallback to an unpinned connection.
- **Authenticate the workstation.** Use mutual TLS with the registered key. Verify client purpose, issuer, validity and the explicit certificate-to-workstation binding on the Gateway. Reject revoked or unmapped credentials. Disable [TLS early data](https://www.rfc-editor.org/rfc/rfc8446.html#section-8). Start with full handshakes on reconnect.
- **Rotate without a bypass.** Distribute current and next pins through managed configuration before rotating certificates. Verify the new key, then retire the old one. Invalid pins leave only the connector offline. Expiry, key revocation and binding removal close live tunnels. Keep private keys and audit settings out of agent launch environments, APIs and logs.

Use the WebSocket as an ordered binary transport. Inside it, run a multiplexed HTTP/2 connection with the Gateway initiating logical requests and the workstation serving them. This inner connection gives ordinary requests, long event feeds and file transfers independent streams and flow control. Use [extended CONNECT for WebSockets](https://www.rfc-editor.org/rfc/rfc8441.html#section-5) only for the two known Outpost socket routes. The outer WebSocket preserves the workstation-initiated connection. Prototype this transport before committing to it. Test the library roles, stream cancellation and memory bounds first.

Negotiate a tunnel version and supported operations before marking a workstation ready. Accept one live binding at a time. Fence off a superseded connection before routing to its replacement. Heartbeats detect lost connections. Retry with backoff and jitter. Cancel work on disconnect and return an explicit offline or uncertain result. Never replay a mutation, keystroke or file commit automatically.

Both ends use a reviewed list of operations. Dispatch to a restricted in-process router. Never forward arbitrary hosts, ports, URLs or loopback requests. The [local request guard](../crates/outpost-server/src/auth.rs) currently grants local ownership based on the trusted transport. Keep that boundary intact. Reject untrusted routing headers and strip cookies, bearer tokens and hop-by-hop headers before constructing inner requests. Apply existing origin, CSRF, size and rate limits at the public edge.

## Know which versions are connected

Before raising the minimum, an administrator can preview who would lose access and why. Use the same comparison function for preview and enforcement. Show active connections separately from last-seen reports, including simultaneous tabs on different builds. Keep the latest authenticated report per workstation or client login, with account, component, platform, declared Outpost release, last-seen time, decision and reason. Report the Gateway's own build separately. Only operators can inspect this inventory. It remains available with recording off.

| Component | Version source | Enforcement point |
| --- | --- | --- |
| Personal server in All-in-One | Compiled [workspace version](../crates/outpost-protocol/src/lib.rs) of the running server | Registration, renewal, every authenticated tunnel handshake and before routing. The installer filename alone cannot prove which server is running. |
| Desktop, iOS and Android accessing Gateway | The running app's compiled Outpost version and product identity | Start of app authorization, token exchange, saved-login use and every new authenticated request or stream. |
| Web app | The [release version](../shared/outpostRelease.ts) embedded in the Gateway-served web bundle | Check the served build at startup and the requesting tab's build on access. Require stale tabs to reload. |
| Machine services behind a workstation | Existing [machine handshake](../crates/outpost-server/src/machines.rs) | The personal server continues to check its own machines. A machine version cannot stand in for the workstation or phone version. |

### Admission rule

Start with one minimum for Outpost's shared release line. The operator explicitly configures a version or `none`. Missing or unreadable policy blocks remote workspace service. Check the workstation and each remote client independently. An out-of-date workstation blocks access to that workspace. An out-of-date phone blocks that phone. A compliant browser can still reach a compliant workstation. Audit on or off makes no difference. The rule applies only to Gateway access.

1. Require a well-formed version declaration even when the administrator has set no minimum yet. Existing [app login types](../crates/outpost-protocol/src/auth.rs) carry no reliable client build. Add explicit release and client-kind metadata to the shared client HTTP path, outside existing strict JSON bodies. Local and hosted servers remain compatible with old clients and ignore the extra headers. Pre-feature clients with no declaration cannot use Gateway workspace routes. Keep public login help, upgrade instructions and logout reachable.
2. Compare [Semantic Versioning precedence](https://semver.org/spec/v2.0.0.html#spec-item-11) numerically and inclusively. A floor of `1.0.12` rejects `1.0.9` and `1.0.12-rc.1` and accepts `1.0.12` and `1.0.13`. Build metadata does not raise precedence. Reject missing, malformed, duplicate or contradictory declarations. Check tunnel and operation compatibility separately. A larger version number never enables unknown operations.
3. Bind the declared build to the authenticated principal and grants. For browser WebSockets and event feeds that cannot add custom headers, issue a scoped, expiring stream grant from a version-checked request or bind the version to an existing launch grant. Revalidate on use, including reattach. A new app build must revalidate a saved login before receiving fresh grants. Prevent one updated tab from blessing every tab sharing its cookie.
4. On a policy increase, stop new admissions under the previous revision, invalidate stale grants and close below-minimum tunnels and active HTTP, WebSocket and event streams. Recheck before releasing queued data. A restart-based rollout can close all connections and readmit only compliant ones. Persist the policy across restarts. Reject an invalid configuration without clearing the last good minimum.
5. Return a stable `upgrade_required` result naming the affected component, observed version and required minimum. For established sockets send a typed close reason where supported. Retain the last authenticated workstation rejection so the phone can distinguish **Update Outpost on your work computer** from **Work computer offline**. Clear the rejection on successful admission or removal. Suppress rapid retries. Offer an operator-approved upgrade route and manual retry. Upgrade and reauthenticate without losing the workspace or history.

Version reporting is a compatibility control under the assumption of conforming employees. A modified binary can lie about its build. TLS authenticates the enrolled key. Proving the code running behind that key would require a separate attestation design. No reported version or capability can switch off required recording.

## What the Gateway can see

The Gateway terminates both encrypted connections. It can inspect requests, responses and both directions of each socket. The Gateway operator is therefore a trusted party even when recording is off. Expose route-class counts, active streams, bytes by direction, latency, queue pressure, rejected versions and close reasons. Keep request bodies, query strings, grant-bearing paths, cookies, credentials and frame payloads out of ordinary access logs, error traces and metrics. Apply the same rule at any public ingress.

The proposed traffic contract below covers **remote client traffic**. Machine RPC, agent-to-agent MCP calls, provider traffic, local indexing and local Desktop traffic stay on their existing paths. A remote action can trigger local work. The audit identifies the initiating action without claiming to observe every downstream effect.

| Traffic | Gateway behavior | Evidence when required |
| --- | --- | --- |
| Static assets, account login, app consent, logout | Serve trusted assets and auth flows at the Gateway. Always permit revocation. | Record access decisions with opaque actor IDs. Exclude passwords, proofs, cookies and tokens. |
| Workspace HTTP, session creation, edits, start, stop, TODOs | Route only approved method and route pairs. Preserve response codes and cancellation. | Record operation, actor, target, resource, intent before dispatch and response status before release. Exclude environment values and secrets. |
| [Terminal](../crates/outpost-server/src/terminal.rs) WebSocket | Decode binary frames and [typed controls](../crates/outpost-protocol/src/terminal.rs). Preserve message boundaries, ordering, resize, focus, acknowledgement and reconnect semantics. | Record exact outbound-to-viewer terminal bytes, initial and subsequent restore chunks, geometry, clear events, timing and control transitions. Record input type, source and length before forwarding. |
| [Chat](../crates/outpost-server/src/chat/socket.rs) WebSocket | Classify commands, prompts, approvals, messages, schedules, updates and grants separately. Validate the action even on an existing socket. | Record typed action, participant, session or channel, decision and outcome. Retain no second Chat transcript. Exclude the file token in the greeting. |
| [History](../crates/outpost-server/src/routes/history.rs) search, context, message and status | Dispatch to the personal [HistoryHub](../crates/outpost-server/src/history/mod.rs). Preserve signed cursors, machine scope and no-store responses. Do not start a scanner, index or model at the Gateway. | Record operation, machine scope, status, result count and byte counts. Exclude search text, cursors, results and embeddings. |
| Files, signed previews, clipboard and images over HTTP, Chat or terminal controls | Authorize every path. Stream bounded chunks. Preserve transfer credits, offsets, cancellation and final commit. Validate signed links at the Gateway. | Record direction, opaque IDs and per-chunk ranges before release. Record final byte count, digest and completion or interruption. Exclude file bodies. |
| Activity, log and installation event feeds | Relay server-sent events incrementally. Cancel on logout or disconnect. | Record subscription, scope, event ranges and close. Exclude payload text. |
| Provider, proxy and machine settings | Treat secret-bearing writes as privileged. Start with an explicit subset. Keep enrollment, installer distribution, machine sockets, webhooks, server secrets and Gateway administration outside the tunnel. | Record permitted action and outcome without configuration values. Reject unsupported operations explicitly. |

Assign every new HTTP route, WebSocket message variant and binary direction a disposition before release. Reject unknown or ambiguous traffic in both modes. Limit transport-only exceptions to a reviewed list such as heartbeats, flow-control credits and shutdown. Validate their shape and size. Never interpret a client-supplied message label as an audit exemption.

### What a terminal recording proves

Suppose Alice attaches from a phone to a running session, submits a task and disconnects. Her recording begins with the screen and scrollback sent on attach. It includes live ANSI bytes until detach. If the agent works for another hour, that hour stays on her workstation. A later attach starts a new recording with the new checkpoint. Two remote viewers get separate records so an auditor can reconstruct what each was sent.

This is replay of the **remote terminal stream**. The [machine PTY loop](../crates/outpost-machine/src/terminal.rs) can rewrite images and consume control sequences before the remote viewer sees them. Replay preserves arbitrary bytes, split UTF-8 and escape sequences. A file or externally referenced image excluded by policy gets a visible placeholder. The player must suppress live clipboard, browser, download and command side effects.

The proposed privacy boundary excludes raw keystrokes and paste bodies, which can include hidden passwords. Text echoed in terminal output and content in the restored screen remain in the recording, potentially including earlier local work. Protect those records accordingly. An auditor can reconstruct the terminal display and input timing. Unseen keystrokes, exact file contents and unattended agent execution are outside the guarantee.

## Administrator control and failure semantics

Start with one Gateway process and one operator-owned setting for that deployment. Provision an explicit choice of `off` or `required` when enabling the service. The setting lives outside the personal workspace, outside the ordinary Outpost account database and outside employee-writable paths. No user role, including a workspace owner, can edit it. No browser setting, app flag, tunnel capability, link, API or per-request override exists. Invalid or missing policy on a Gateway prevents remote workspace service. Ordinary local and hosted installations need no policy.

Use a controlled restart for policy changes. Stop admissions, close all old sockets and streaming responses, fence the old tunnel generation, then start with the validated setting. Invalidate outstanding workspace grants and connections across that boundary. An existing account login must pass the new policy on its next request. A transition to `required` is complete only when no unrecorded path remains. A transition back to `off` needs the same administrative procedure. It never deletes earlier recordings. Infrastructure operators control the service and its storage. An employee with operating system administration rights on the Gateway itself would be outside this trust model.

### One forwarding rule for both directions

Every remote workspace operation goes through the same sequence. Authenticate, authorize, classify, apply the deployment policy, then forward. Only the final step owns the destination writer. With `off`, bypass storage and keep the other checks. With `required`, a durable receipt for that operation is a prerequisite to forwarding.

1. Reserve a recording ID and commit the start event before opening a workspace stream or sending a request that could launch an agent. This includes the terminal start flag. On reconnect, start a new segment linked to the previous session.
2. Assign ordered sequence numbers per interaction. Preserve direction, account, workstation, login reference, session, time, operation and policy revision. Generate the evidence defined in the table. Use an append-only, access-restricted journal on a company-managed encrypted volume. Keep storage and deletion permissions separate from employee accounts.
3. Commit bounded batches. Release only the exact contiguous prefix confirmed durable after a successful storage sync. A queue insertion, buffered write or background upload is insufficient. Check revocation again before release. Grant terminal and HTTP/2 flow-control credit only as downstream capacity allows.
4. Bound queues by bytes and wait time. Propagate pressure to the sender. On disk full, permission failure, sync failure, timeout or an ambiguous receipt, release none of the affected bytes. Cancel affected remote streams, reject new work using the failed store and alert the operator. Never fall back to `off`. Recovery requires a successful durable write and a fresh attachment.
5. Finalize with a close reason and last committed sequence. Recover valid records after a crash and flag missing ends or gaps as incomplete. A committed intent can survive a failed delivery. Record an unknown outcome when necessary and never automatically repeat the action.

Closing a remote connection does not undo a command already delivered. It must leave the personal server, locally connected viewers and existing agent processes running. Audit failure must never prevent logout, revocation or an emergency disconnect.

## Build order

1. **Prove the boundary.** Inventory routes and messages, capture ordinary installation baselines and prove the pinned tunnel and minimum version check with two synthetic workstations. Measure interactive latency during a large transfer. Stop here if flow control, isolation or cancellation fails.
2. **Prove the clients.** Implement employee registration, client version reporting and upgrade handling. Run web and app login flows with recording explicitly off. Complete an end-to-end session through terminal attach, resume, revocation and offline recovery. Keep unsupported remote operations closed.
3. **Prove enforcement.** Add the single mandatory gate, a fault-injectable durable journal and read-only replay. Verify both policy transitions, concurrent viewers and local continuity. No pilot with required auditing until the failure tests pass.
4. **Complete coverage.** Add Chat, files, history and event feeds using the same policy boundary. Check every route and supported client, run sustained load tests and confirm ordinary installations still work before claiming compatibility.

Keep SSO, cross-server RAG, a separate recording service, active-active Gateway clustering and auditing direct local work out of this first version.

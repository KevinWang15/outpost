# Outpost Gateway

**Engineering proposal · 14 December 2026 · baseline `2ff6770`**

**Implementation status.** The development build supports browser login, token pairing for local and hosted workspaces, Machines, Sessions and History Search over pinned TLS. Pairing can also grant interactive access to running terminals. In required mode the Gateway records the remote display stream and input activity before forwarding traffic. Operators can [replay recordings](#record-and-replay-a-remote-terminal) in the host-only console. Native app sign-in, SSO, remote session management, Chat and file transfers remain future work. Use an isolated lab with synthetic histories. See [Running the development build](#running-the-development-build) and the [test plan](GATEWAY-TEST-PLAN.md).

## What the employee does

1. Sign in to the Gateway provided by IT. Replace the temporary password on first login.
2. Choose **Generate pairing token**, then **Copy**. Keep the token private. It works once and expires after five minutes.
3. Open the Outpost server you want to connect in a browser. Use its usual address. If prompted, sign in to the workspace you want to share.
4. Choose **Connection preferences → Gateway connection** or open `/gateway/connect` on that server. Paste the token and choose **Review connection**.
5. Check the server address, workspace, Gateway address, Gateway account and audit notice. Only proceed with a token you generated yourself. Enter a server name. If this account should also be able to view and type into running terminals, select **Allow remote terminal access** and review the additional disclosure. Choose **Connect server**.
6. Return to **Your servers** on the Gateway. Choose **Open**, review the notice and continue to the usual Machines page.
7. Choose a machine to see its sessions. Select **Open terminal** beside a running terminal if access was granted, or open **History search** in the sidebar. The **Servers** button shows the current server and audit policy. Use it to switch servers.

Repeat with a fresh token for each server. On a hosted server, only the signed-in workspace is paired. The server and Gateway accounts can have different email addresses. Searches run on the selected server across the machines indexed for that workspace. Keep the server running. It reconnects at startup and direct access continues if the Gateway goes offline.

## One workspace for direct and remote access

[Server selection](../frontend/gateway/ServerSelection.tsx) mounts the [standard workspace](../frontend/Root.tsx) after acknowledgement. The sidebar, machine list, session table, History Search dialog and account menu use the same components as direct access. The remote view hides unsupported actions. The Gateway owns sign-in, pairing, server selection and policy notices.

[Workspace requests](../frontend/workspace/useWorkspace.ts) use the existing API paths. Each remote request carries the selected server ID and the policy revision displayed by that tab. If the revision changes, the Gateway rejects the request with HTTP 412, even if another tab already accepted the new policy. The browser refreshes the notice without replaying the request. Account requests stay at the signed-in origin. Switching servers unmounts the old workspace, cancels pending reads and clears cached data. Identical machine IDs on different servers stay independent.

A change in terminal permission changes the policy revision. After a Gateway restart, a review while the paired server is offline covers only read access. If the server reconnects with terminal access enabled, the user must review that permission before proceeding. A temporary disconnect with unchanged permissions preserves the review.

One [route table](../crates/outpost-server/src/routes/reads.rs) defines the method, path, handler and result count for each supported read. Both tunnel endpoints check the method and canonical path. The personal server binds each handler to the owner fixed by pairing. A separate [terminal route](../crates/outpost-server/src/gateway/terminal.rs) is available on the tunnel only when the owner granted terminal access. The Gateway has no general proxy to the server. Each newly supported feature should reuse its regular client and handler, with an explicit decision about admissible data and auditing before enabling the UI.

The [web history types](../crates/outpost-protocol/src/history.rs) define which fields the paired server sends for search, context and message pages. The existing History Search component uses the generated TypeScript bindings. A new MCP field stays on the personal server until included in the web types. An invalid page fails the request. Transcript text, including tool output, passes through unchanged. Indexing failures appear as a warning with details available on the personal server.

## Target experience for remote terminals and native clients

The full product will also accept the Gateway address in Desktop, iOS and Android. The selected workspace will include local, WSL, SSH and outbound machines. Only the Gateway needs a public address. When a server is offline, offer retry and keep the user's selection.

### What employees see before connecting

Display the verified company address, account, server name, recording policy, retention period and who can review recordings. The following wording is proposed for the two states.

> **Remote recording required**
>
> Your company records the restored screen and terminal output sent to remote viewers. It records input timing and size. Text visible on screen can include sensitive information. Local work can appear if a remote viewer sees it. To decline, cancel remote access. You can continue using Desktop locally.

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
             pinned TLS + server credential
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

Use a separate startup branch in [the server entry point](../crates/outpost-server/src/main.rs) for `OUTPOST_MODE=gateway`. Keep this distinction private to the server. Leave the public deployment values alone. The [web auth gate](../frontend/auth/AuthGate.tsx) accepts `local` and `hosted`, and [native clients](../crates/outpost-client/src/auth.rs) require a server origin without a path. Gateway presents the hosted contract at the root of a single HTTPS origin.

| Component | Responsibility |
| --- | --- |
| Gateway | Serve trusted web assets, hosted account and app login, paired servers, remote grants, routing, traffic policy and optional durable audit. |
| Personal server | Own all targets, sessions, credentials for machines, files, Chat state, history, model and embeddings. Run one outbound connector per paired workspace. |
| Machine service | Continue running terminals, ACP hosts and MCP tools as today. A machine enrolled through a personal server stays there. |
| Clients | Use existing URLs, cookies, browser approval, app tokens and streaming formats. Official builds add version reporting and a clear upgrade message. One client build must work against all three server modes. |

Do not construct the full [workspace application state](../crates/outpost-server/src/app.rs) at the Gateway. It starts machinery for local targets, history, jobs and sessions. Extract only the shared hosted authentication, request guards and static asset handling needed by both routers. Keep the audit store separate from ordinary activity logs, RAG, exports and webhooks.

An unprovisioned installation starts no connector, opens no extra port, performs no Gateway discovery or DNS lookup and creates no audit files. It needs no new account, setup step or enrollment prompt. Keep the company setup page outside the in-app guide, onboarding and ordinary installation flow.

## One Gateway account, multiple Outpost servers

### Registration and removal

Each Gateway has its own account database. Signup defaults to closed. An administrator can create accounts and distribute temporary passwords privately. An employee must choose a different password before receiving a login cookie. An operator can explicitly enable email-verified signup. SSO can later provide the same account identity.

1. An authenticated browser asks the Gateway for a token. It contains the tunnel address, the Gateway public-key pin and a random 256-bit invitation. The Gateway keeps an in-memory digest with the issuing account and login. The invitation expires after five minutes. A fresh token for the same account supersedes the previous one. Signing out, changing the password or restarting the Gateway invalidates outstanding tokens.
2. The employee opens the setup page on the chosen server. GET only displays the page. A same-origin POST sends the pasted token under the server's existing sign-in and CSRF rules. The server verifies the Gateway over pinned WSS and requests the Gateway account email and audit notice. Preview gives no workspace access. Confirmation must match the preview and the same workspace login. Keep tokens out of URLs, logs and persistent browser storage.
3. On confirmation the personal server checks that the Gateway account and audit notice still match the preview. A change requires a new review. It then generates an independent random 256-bit reconnect credential and sends the credential digest and chosen name over the pinned connection. The Gateway consumes the invitation once, checks the login again, assigns a fresh server ID and stores the account, ID, name and digest. A duplicate name cannot replace an existing server. If the response is lost, remove the offline entry on the Gateway and generate a new token.
4. The selected server stores the credential and Gateway destination per workspace in its private Outpost database. Each workspace can join one Gateway at a time. Its outbound connection starts immediately. The Gateway lists only the signed-in account's servers. Each remote operation selects a server explicitly. The Gateway checks ownership before routing and requires acknowledgement of the policy revision for that server.
5. **Disconnect** on the chosen server stops the connector and forgets that workspace’s saved connection. **Remove server** on the Gateway revokes the credential even if the machine is offline. It also closes any live tunnel and cancels pending reads. Other servers on the same account keep working. Pair again with a new token to restore access.

The server resolves ownership from the existing request guard and session. A local server has one workspace. On a hosted server each verified user has an independent connection, confirmation and history index. Signing out of the server leaves a confirmed connection running. Changing or resetting the hosted password invalidates the connection for future requests and restarts. Pair again to restore access. Production hosted servers check every resolved Gateway address before dialing, including on reconnect. As with hosted webhooks, private destinations are blocked.

### Sign-in for each remote client

The employee uses the existing hosted web login or the [native browser approval and PKCE flow](../crates/outpost-server/src/routes/desktop.rs). The Gateway handles the entire exchange, including requests made before the account is known. Public credentials terminate there.

The Gateway checks that the selected server belongs to the signed-in account. It gives the workstation a request-scoped identity on the authenticated tunnel. The connector invokes workspace operations as the owner bound at pairing. A tunnel request cannot select another owner. Preserve the remote actor and login separately for permissions, cancellation and auditing.

The response uses the public origin and Gateway account. The Gateway owns public terminal launch, resume and activation grants, Chat file grants and signed download links. Translate these at typed boundaries into private workstation operations. Never expose a workstation token, private URL or local login to a remote client.

Bind grants to the login, workstation, resource, permitted action, expiry and binding generation. Preserve [single-use launch and reusable resume semantics](../crates/outpost-server/src/signed.rs). A socket can arrive with only its launch token. Validate it before choosing the tunnel. Recheck live authorization and current audit policy on every attach, resume and activation. Logout, expiry, revocation and reassignment must cancel affected HTTP streams, event feeds and sockets. Reassignment invalidates old grants even if both workstations use the same target and session IDs.

### The authenticated tunnel

Use a dedicated Gateway tunnel listener. The workstation dials out through WSS. It never opens a public listener or exposes the bundled loopback port. The public client address can use ordinary enterprise HTTPS infrastructure. The tunnel connection must terminate at the intended Gateway, using TLS passthrough if a network load balancer sits in front.

- **Authenticate the Gateway.** Require TLS 1.3, a chain trusted by the operating system, validity and [server name verification](https://www.rfc-editor.org/rfc/rfc9525.html). Before sending a token, check the SHA-256 digest of the leaf certificate's DER SubjectPublicKeyInfo against the pin copied from the trusted Gateway page. Refuse redirects and unpinned retries.
- **Authenticate the personal server.** Require its assigned ID and reconnect credential on each tunnel handshake. Check the digest against the stored value for that ID. The invitation is valid only at the pairing endpoint. Reconnects use full TLS handshakes.
- **Rotate the Gateway key.** Renewing a certificate with the same key preserves the pin. The optional `nextPin` distributes a second pin in newly generated tokens. Existing installations without the new pin need to pair again for a key change. Pin mismatch leaves the connector offline. Certificate expiry closes live tunnels. Keep credentials out of agent launch environments, APIs and logs.

Use the WebSocket as an ordered binary transport. Inside it, run a multiplexed HTTP/2 connection with the Gateway initiating logical requests and the workstation serving them. This inner connection gives ordinary requests, long event feeds and file transfers independent streams and flow control. Use [extended CONNECT for WebSockets](https://www.rfc-editor.org/rfc/rfc8441.html#section-5) only for the two known Outpost socket routes. The outer WebSocket preserves the workstation-initiated connection. Prototype this transport before committing to it. Test the library roles, stream cancellation and memory bounds first.

Negotiate a tunnel version and supported operations before marking a workstation ready. Accept one live tunnel per paired server. Fence off a superseded connection before routing to its replacement. The connector waits up to 10 seconds for the readiness probe after WebSocket upgrade. Both peers send HTTP/2 keepalives after 20 seconds of inactivity and allow 10 seconds for a reply. This lets the personal server detect a silent network failure and reconnect with backoff and jitter. Cancel work on disconnect and return an explicit offline or uncertain result. Never replay a mutation, keystroke or file commit automatically.

Both ends use a reviewed list of operations. Dispatch to a restricted in-process router. Never forward arbitrary hosts, ports, URLs or loopback requests. The [local request guard](../crates/outpost-server/src/auth.rs) currently grants local ownership based on the trusted transport. Keep that boundary intact. Reject untrusted routing headers and strip cookies, bearer tokens and hop-by-hop headers before constructing inner requests. Apply existing origin, CSRF, size and rate limits at the public edge.

## Know which versions are connected

Before raising the minimum, an administrator can preview who would lose access and why. Use the same comparison function for preview and enforcement. Show active connections separately from last-seen reports, including simultaneous tabs on different builds. Keep the latest authenticated report per workstation or client login, with account, component, platform, declared Outpost release, last-seen time, decision and reason. Report the Gateway's own build separately. Only operators can inspect this inventory. It remains available with recording off.

| Component | Version source | Enforcement point |
| --- | --- | --- |
| Personal server in All-in-One | Compiled [workspace version](../crates/outpost-protocol/src/lib.rs) of the running server | Pairing, every authenticated tunnel handshake and before routing. The installer filename alone cannot prove which server is running. |
| Desktop, iOS and Android accessing Gateway | The running app's compiled Outpost version and product identity | Start of app authorization, token exchange, saved-login use and every new authenticated request or stream. |
| Web app | The [release version](../shared/outpostRelease.ts) embedded in the Gateway-served web bundle | Check the served build at startup and the requesting tab's build on access. Require stale tabs to reload. |
| Machine services behind a workstation | Existing [machine handshake](../crates/outpost-server/src/machines.rs) | The personal server continues to check its own machines. A machine version cannot stand in for the workstation or phone version. |

### Admission rule

Start with one minimum for Outpost's shared release line. The operator explicitly configures a version or `none`. Missing or unreadable policy blocks remote workspace service. Check the workstation and each remote client independently. An out-of-date workstation blocks access to that workspace. An out-of-date phone blocks that phone. A compliant browser can still reach a compliant workstation. Audit on or off makes no difference. The rule applies only to Gateway access.

1. Require a well-formed version declaration even when the administrator has set no minimum yet. Existing [app login types](../crates/outpost-protocol/src/auth.rs) carry no reliable client build. Add explicit release and client-kind metadata to the shared client HTTP path, outside existing strict JSON bodies. Local and hosted servers remain compatible with old clients and ignore the extra headers. Pre-feature clients with no declaration cannot use Gateway workspace routes. Keep public login help, upgrade instructions and logout reachable.
2. Compare [Semantic Versioning precedence](https://semver.org/spec/v2.0.0.html#spec-item-11) numerically and inclusively. A floor of `1.0.12` rejects `1.0.9` and `1.0.12-rc.1` and accepts `1.0.12` and `1.0.13`. Build metadata does not raise precedence. Reject missing, malformed, duplicate or contradictory declarations. Check tunnel and operation compatibility separately. A larger version number never enables unknown operations.
3. Bind the declared build to the authenticated principal and grants. For browser WebSockets and event feeds that cannot add custom headers, issue a scoped, expiring stream grant from a version-checked request or bind the version to an existing launch grant. Revalidate on use, including reattach. A new app build must revalidate a saved login before receiving fresh grants. Prevent one updated tab from blessing every tab sharing its cookie.
4. On a policy increase, stop new admissions under the previous revision, invalidate stale grants and close below-minimum tunnels and active HTTP, WebSocket and event streams. Recheck before releasing queued data. A restart-based rollout can close all connections and readmit only compliant ones. Persist the policy across restarts. Reject an invalid configuration without clearing the last good minimum.
5. Return a stable `upgrade_required` result naming the affected component, observed version and required minimum. For established sockets send a typed close reason where supported. Retain the last authenticated workstation rejection so the phone can distinguish **Update the selected Outpost server** from **Server offline**. Clear the rejection on successful admission or removal. Suppress rapid retries. Offer an operator-approved upgrade route and manual retry. Upgrade and reauthenticate without losing the workspace or history.

Version reporting is a compatibility control under the assumption of conforming employees. A modified binary can lie about its build. The reconnect credential authenticates a paired server. Proving the code running behind that key would require a separate attestation design. No reported version or capability can switch off required recording.

## What the Gateway can see

The Gateway terminates both encrypted connections. It can inspect requests, responses and both directions of each socket. The Gateway operator is therefore a trusted party even when recording is off. Expose route-class counts, active streams, bytes by direction, latency, queue pressure, rejected versions and close reasons. Keep request bodies, query strings, grant-bearing paths, cookies, credentials and frame payloads out of ordinary access logs, error traces and metrics. Apply the same rule at any public ingress.

The proposed traffic contract below covers **remote client traffic**. Machine RPC, agent-to-agent MCP calls, provider traffic, local indexing and local Desktop traffic stay on their existing paths. A remote action can trigger local work. The audit identifies the initiating action without claiming to observe every downstream effect.

| Traffic | Gateway behavior | Evidence when required |
| --- | --- | --- |
| Static assets, account login, app consent, logout | Serve trusted assets and auth flows at the Gateway. Always permit revocation. | Record access decisions with opaque actor IDs. Exclude passwords, proofs, cookies and tokens. |
| Workspace HTTP, session creation, edits, start, stop, TODOs | Route only approved method and route pairs. Preserve response codes and cancellation. | Record operation, actor, target, resource, intent before dispatch and response status before release. Exclude environment values and secrets. |
| [Terminal](../crates/outpost-server/src/terminal.rs) WebSocket | Decode binary frames and [typed controls](../crates/outpost-protocol/src/terminal.rs). Preserve message boundaries, ordering, resize, focus, acknowledgement and reconnect semantics. | Record exact outbound-to-viewer terminal bytes, initial and subsequent restore chunks, geometry, clear events, timing and control transitions. Record input type, source and length before forwarding. |
| [Chat](../crates/outpost-server/src/chat/socket.rs) WebSocket | Classify commands, prompts, approvals, messages, schedules, updates and grants separately. Validate the action even on an existing socket. | Record typed action, participant, session or channel, decision and outcome. Retain no second Chat transcript. Exclude the file token in the greeting. |
| [History](../crates/outpost-server/src/routes/reads.rs) search, context, message and status | Dispatch to the personal [HistoryHub](../crates/outpost-server/src/history/mod.rs). Preserve signed cursors, machine scope and no-store responses. Do not start a scanner, index or model at the Gateway. | Record operation, machine scope, status, result count and byte counts. Exclude search text, cursors, results and embeddings. |
| Files, signed previews, clipboard and images over HTTP, Chat or terminal controls | Authorize every path. Stream bounded chunks. Preserve transfer credits, offsets, cancellation and final commit. Validate signed links at the Gateway. | Record direction, opaque IDs and per-chunk ranges before release. Record final byte count, digest and completion or interruption. Exclude file bodies. |
| Activity, log and installation event feeds | Relay server-sent events incrementally. Cancel on logout or disconnect. | Record subscription, scope, event ranges and close. Exclude payload text. |
| Provider, proxy and machine settings | Treat secret-bearing writes as privileged. Start with an explicit subset. Keep enrollment, installer distribution, machine sockets, webhooks, server secrets and Gateway administration outside the tunnel. | Record permitted action and outcome without configuration values. Reject unsupported operations explicitly. |

Assign every new HTTP route, WebSocket message variant and binary direction a disposition before release. Reject unknown or ambiguous traffic in both modes. Limit transport-only exceptions to a reviewed list such as heartbeats, flow-control credits and shutdown. Validate their shape and size. Never interpret a client-supplied message label as an audit exemption.

### What a terminal recording proves

Each remote attachment has its own recording ID. The Gateway requests the current terminal screen with zero extra scrollback, then captures ordered ANSI output, geometry changes and clears until detach. The restored buffers can contain earlier local work. A local action visible to remote viewers appears in their recordings. If an agent keeps running for an hour after everyone disconnects, that hour stays on the workstation. A new attachment gets a new screen snapshot.

The recording describes the **remote terminal stream**. The [machine PTY loop](../crates/outpost-machine/src/terminal.rs) can rewrite images or consume control sequences before the Gateway sees them. The [recorder](../crates/outpost-server/src/gateway/audit/recording.rs) preserves the exact outbound bytes, including partial UTF-8 or ANSI sequences, with sequence numbers and monotonic timing. The [player](../frontend/gateway-admin/review.ts) uses the same display decoder as the live view. It has no input channel to the machine and disables terminal clipboard requests and link activation.

Raw keystrokes and paste bodies never go into the input log. It records timing and byte counts. Echoed commands, visible passwords and other displayed secrets remain in the protected screen recording. History Search logs only metadata, though text printed in a terminal can also appear on screen.

In required mode the Gateway commits an attachment start before contacting the terminal. Each display update and input event must pass the same SQLite transaction and storage checks before it can cross the relay. A burst of already available output can share a commit and timestamp, up to 32 messages and 128 KiB per batch. The Gateway keeps the original message boundaries and waits for the browser to render before returning flow-control credits. A committed frame can survive failed delivery. It proves what the Gateway authorized for forwarding, without proving that the viewer saw it. A missing end record means the attachment may be live or interrupted.

The journal updates the frame count and total display bytes in the same transaction as each batch. Before playback, the reviewer checks the sequence and totals against the stored frames. A gap, missing tail or size mismatch stops playback. These checks detect incomplete data and do not authenticate the contents. Older recordings remain playable and are labelled when totals are unavailable.

## Administrator control and failure semantics

Start with one Gateway process and one operator-owned setting for that deployment. Provision an explicit choice of `off` or `required` when enabling the service. The setting lives outside the personal workspace, outside the ordinary Outpost account database and outside employee-writable paths. The operator can edit it on the host or through the [optional admin console](#open-the-gateway-admin-console). Employees have no override in their accounts, apps, requests or tunnels. Invalid or missing policy on a Gateway prevents remote workspace service. Ordinary local and hosted installations need no policy.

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
2. **Prove the clients.** Extend pairing to native clients and add client version reporting and upgrade handling. Run web and app login flows with recording explicitly off. Complete an end-to-end session through terminal attach, resume, revocation and offline recovery. Keep unsupported remote operations closed.
3. **Prove enforcement.** Add the single mandatory gate, a fault-injectable durable journal and read-only replay. Verify both policy transitions, concurrent viewers and local continuity. No pilot with required auditing until the failure tests pass.
4. **Complete coverage.** Add Chat, files, history and event feeds using the same policy boundary. Check every route and supported client, run sustained load tests and confirm ordinary installations still work before claiming compatibility.

Keep SSO, cross-server RAG, a separate recording service, active-active Gateway clustering and auditing direct local work out of this first version.

## Running the development build

Use an isolated lab with disposable accounts and synthetic histories. This milestone uses the browser and supports remote control of running terminals when explicitly granted at pairing. The personal server lists machines and sessions and runs searches against its existing index. The public Gateway has no machine service, model or history index.

Remote summaries include machine names, session names, tools, project paths, activity and status. The paired server removes machine connection details, session launch settings and private activity details before sending summaries. History Search exposes indexed conversations and tool output to the paired account. These messages can themselves contain sensitive data.

### Start the Gateway

Follow [Contributing](../CONTRIBUTING.md) for prerequisites. Build the client before the server so the isolated recording player is embedded in the admin listener.

```sh
npm run build:client
cargo build --locked -p outpost-server -p outpost-machine
```

A Rust-only build without the player assets can still capture terminal traffic. Rebuild the binary after changing admin assets. Keep `dist/audit` outside the public web root. Use a clean data directory. Gateway accounts and paired servers live under its `gateway/` subdirectory. Only the Gateway operator needs to configure TLS. Use a PEM chain and private key for the Gateway host. The personal server must trust the issuing CA through its system trust store. A loopback lab needs a certificate with `127.0.0.1` as an IP subject alternative name.

Set `OUTPOST_GATEWAY_CONFIG` to an operator-controlled JSON file. On Unix the Gateway rejects a group-writable or world-writable configuration file or containing directory. Keep the configuration, TLS private key, Gateway account directory and audit journal outside the public client directory. Startup checks these paths when a client directory is configured. Keep old journals and exported data outside it as well. This example uses loopback only.

```json
{
  "tunnelListen": "127.0.0.1:7443",
  "tls": {
    "certificate": "/lab/gateway.crt",
    "privateKey": "/lab/gateway.key"
  },
  "signupOpen": false,
  "minimumVersion": "none",
  "audit": { "mode": "off" }
}
```

Create a user in the same data directory as the Gateway. The command prints a random password once. It expires in 24 hours. Verify the employee's identity and send it through a private channel. Repeating the command can replace an unused invitation. It cannot overwrite an activated account.

```sh
target/debug/outpost-server --mode gateway --data-dir /lab/service --create-user alex@example.org

OUTPOST_GATEWAY_CONFIG=/lab/gateway.json PUBLIC_APP_URL=http://127.0.0.1:7300 \
  target/debug/outpost-server --mode gateway --port 7300 --data-dir /lab/service --client-dir dist/client
```

An existing Outpost server with Gateway support can pair without a restart. For an isolated lab, use a disposable OS user with synthetic histories. Choose either of these examples. The hosted example uses a separate browser hostname so its login cookie stays separate from the Gateway cookie.

```sh
target/debug/outpost-server --mode local --port 6620 --data-dir /lab/personal --client-dir dist/client

PUBLIC_APP_URL=http://localhost:7301 \
  target/debug/outpost-server --mode hosted --port 7301 --data-dir /lab/hosted --client-dir dist/client
```

Open the Gateway at `http://127.0.0.1:7300` and follow [the employee steps](#what-the-employee-does) with the chosen server at `http://127.0.0.1:6620` or `http://localhost:7301`. The six forwarded HTTP reads are `GET /api/targets`, `GET /api/targets/{target_id}/sessions`, `GET /api/history/status` and the existing POST reads at `/api/history/search`, `/api/history/context` and `/api/history/message`. JSON requests are limited to 32 KiB and responses to 8 MiB. Remote queries and replies pass through the Gateway. Pairing does not upload a history archive or index.

The browser listener is restricted to loopback. **Never publish a development listener.** A public deployment needs an HTTPS origin and production configuration. The token uses the hostname from `PUBLIC_APP_URL` and the port of `tunnelListen`. Route that port through to the Gateway without terminating TLS upstream. The optional `nextPin` uses unpadded base64url encoding of the SHA-256 digest described above.

Omitting `signupOpen` keeps registration closed. With closed registration, mail is optional and the password recovery UI is available when mail is configured. Set `signupOpen` to `true` to enable self-registration and verification. Production signup requires a mail provider. Development mode can return verification links directly to the caller.

### Open the Gateway admin console

The console is optional and disabled by default. To enable it, add `"adminListen": "127.0.0.1:7444"` as a top-level field in the file named by `OUTPOST_GATEWAY_CONFIG` and restart the Gateway.

The listener accepts only the literal IPv4 address `127.0.0.1`. A wildcard, another address, IPv6, a hostname or an occupied port stops startup. The public web listener, personal servers and tunnels have no admin routes. Keep the admin port out of the public ingress, reverse proxies and container port publishing.

1. Open `http://127.0.0.1:7444` on the Gateway host. The startup output lists the console URL and the path of a temporary `admin-*.token` file in the private Gateway data directory.
2. Read the file as the Gateway operator and paste its contents into **Admin token**. The token grants permission to edit policy and read the journal. It rotates on every restart. Treat it as a secret. The page keeps it in memory and sends it only to the admin listener. **Lock** or reload the page to clear the browser copy.
3. Open **Audit log** to see the latest 50 events. Use **Older** and **Newer** to page through records. The **Terminal recordings** filter selects attachments across the journal. Text and other event filters apply to the displayed page. **Details** shows the exact recorded IDs and operation metadata. Current account emails and server names come from a separate lookup. A removed server may appear by ID. Use the recorded IDs for historical attribution.
4. In **Settings**, edit the recording requirement, employee notice, minimum version or signup policy. Opening signup in production requires configured email delivery. **Save for restart** writes the operator configuration file. **Running now** continues to show the active settings. A stale save is rejected. Use **Reload settings** to read the latest saved values.
5. Restart the Gateway through its normal service manager. Check the running settings with the new token. Saving a change never interrupts active connections or switches the running policy.

The configuration must be a writable regular file in an operator-controlled directory for saves to succeed. On Unix the service account must own the file. Saves use a private temporary file and an atomic rename in the same directory. On Windows, restrict access to the configuration and service data directory with host ACLs. Manage the admin address, tunnel listener, TLS material, pins and journal location directly on the host.

When enabling audit for the first time from `{"mode":"off"}`, the console provisions `gateway/audit.sqlite` under the service data directory. For a separate protected volume, preconfigure the journal below. Disabling audit retains the configured database and notice under `audit.archive`. After restart the writer stays closed, and the console can still review that archive. Re-enabling requires the retained file to exist. The console cannot delete records or choose an arbitrary file.

### Record and replay a remote terminal

1. Enable **Require auditing** in the [Gateway admin console](#open-the-gateway-admin-console). Enter the employee notice, choose **Save for restart**, restart the Gateway and check **Running now**. The operator controls this requirement. No pairing or viewer can turn it off.
2. Start a terminal on the chosen Outpost server. Grant **Allow remote terminal access** during [pairing](#what-the-employee-does). The default and existing pairings remain read-only. Disconnect and pair again with a fresh token to change this permission.
3. In the Gateway browser, open that server, review the notice and select **Open terminal** beside the running session. Check the recording indicator. Type a command, resize the original terminal and select **Disconnect**. This leaves the original terminal running.
4. In the admin console, choose **Audit log → Terminal recordings → Replay**. The initial screen is restored automatically. Use Space to play or pause, the arrow keys to jump five seconds, Home or End to jump to the boundaries, or drag the activity timeline. Playback speed ranges from 0.5× to 8×.
5. Teal bars measure output bytes per interval. Amber marks show intervals with remote input. Hover to inspect timestamps and byte counts. Playback reads bounded pages from the journal. Rewinding rebuilds the terminal from the initial snapshot, so seeking through a long recording can take time. Reopen a live or interrupted recording to see the latest committed frames.

The browser uses a same-origin, authenticated WebSocket at `/api/gateway/terminal`. It supplies the selected server, policy revision, client release, machine and session in its first message. The Gateway checks the current login, ownership, versions, acknowledgement and pairing permission, then opens a dedicated stream on the pinned tunnel. The paired server uses the existing terminal broker with the paired owner and launch disabled. The viewer follows the existing grid. It cannot request a new terminal, launch ticket, resume token, attachment transfer or Chat operation through this channel.

The browser checks the connection on wake and periodically while connected. If an established connection goes silent or breaks unexpectedly while online, the browser tries a fresh attachment. The Gateway checks access again and starts a separate recording when required. The browser never resends input. An explicit refusal or recording failure stops the viewer.

### Exercise policy changes

Replace `minimumVersion` with an inclusive release such as `1.0.12` to enforce a minimum independently on the running personal server and the browser build. Both must declare a valid release even with `"none"`. Operator logs show connection and version changes. Workstation upgrades require restarting the connector. Versions are self-reported. Inventory and impact preview remain planned.

To require auditing, provision a dedicated, empty file on the protected audit volume. For a new lab, run the following as the Gateway service account. The command stops if the directory already exists. Preserve the existing journal on upgrades.

```sh
mkdir -m 0700 /lab/protected && (umask 077 && set -C && : > /lab/protected/workspace-audit.sqlite)
```

Provide an operator notice describing who reviews records and how long they are retained. Replace the complete `audit` setting and restart the Gateway.

```json
{
  "mode": "required",
  "database": "/lab/protected/workspace-audit.sqlite",
  "notice": "IT reviews these events and retains them for 30 days."
}
```

A restart invalidates previous acknowledgements. Review the notice again for each server. Required mode commits the acknowledgement before granting access, then records each workspace request before dispatch and each response before release. A failed commit blocks remote workspace access until storage is repaired and the Gateway is restarted. Direct work, logout and revocation remain available. With auditing off the Gateway writes no audit events and leaves earlier records intact.

### Inspect the audit journal

**Read-only reviewers use host OS permissions.** Gateway sign-in, server ownership and pairing confer no audit privileges. Give reviewers individual host accounts with permission to execute the binary, traverse the journal directory and read the file. Keep the admin token, service account, configuration, TLS key and account database private.

For a reviewer group, provision a separate protected journal directory or provide a consistent snapshot. Keep the Gateway data directory private to the service account.

| Unix access | Directory | Journal |
| --- | --- | --- |
| Gateway service account only | `0700` | `0600` |
| Service account and a dedicated read-only reviewer group | `0750` | `0640` |

For group access, set the group on both paths before starting the service. The service account owns both. Keep the parent directories under operator control. On Unix the Gateway checks the file identity, owner, group, link count, file permissions and directory write permissions before each write. Avoid rotating a live file by renaming it. On Windows, configure equivalent access through the host ACLs. Outpost does not validate Windows ACLs.

Run the standalone reader on the host or on a protected, consistent snapshot. It opens SQLite read-only, loads no service configuration and starts no listeners. Each line is one JSON event. The first command returns the latest 100 events in ascending sequence order. The second starts at the beginning. Pass the last returned `seq` as `--after` to continue. The page limit is 1 to 1,000. Treat output and exports as sensitive.

```sh
outpost-server --read-audit /lab/protected/workspace-audit.sqlite
outpost-server --read-audit /lab/protected/workspace-audit.sqlite --after 0 --limit 500
```

- An `acknowledgement` records the account, login, paired server and revision. Compare `noticeSha256` with the SHA-256 digest of the exact UTF-8 string in `audit.notice`. Keep copies of deployment policies if reviewers need the original wording.
- Match `request` and `response` by `operationId` across pages. Operations can overlap. A lone request can still be running or have an uncertain outcome. A committed response records the status and counts available before release. Delivery to the browser can still fail.
- The command exports metadata. For terminals it includes machine and session IDs, elapsed time and the close reason when available. It omits frame bodies. The SQLite file itself contains [sensitive screen recordings](#what-a-terminal-recording-proves). Anyone who can read the file can also read those contents. There is no automatic deletion.

The host administrator controls storage and can modify the database. File permissions alone cannot provide tamper evidence against that administrator. The operator manages encryption, backups, retention and monitoring of access to the journal itself.

# Outpost Gateway

The optional Gateway lets a signed-in browser or native Outpost app reach a paired server. The server can be an all-in-one installation or a hosted deployment. The operator runs the public endpoint, chooses the minimum client and server versions, and decides whether to require auditing. The employee keeps the machines, sessions and history index on the paired server.

The web client and native apps use the same Gateway account. SSO remains future work. See the [development setup](#running-the-development-build) and [test plan](GATEWAY-TEST-PLAN.md).

## What the employee does

1. Sign in to the Gateway provided by IT. Replace the temporary password on first login.
2. Choose **Generate pairing token**, then **Copy**. Keep the token private. It works once and expires after five minutes.
3. Open the Outpost server you want to connect in a browser. Use its usual address. If prompted, sign in with the account you want to use remotely.
4. Choose **Connection preferences → Gateway connection** or open `/gateway/connect` on that server. Paste the token and choose **Review connection**.
5. Check the server, Gateway address, Gateway account and audit notice. **The Gateway account gets the same access you have on this server.** It can run commands, change settings, transfer files and search conversations. Enter a name and choose **Connect server** only if you recognize the account and trust the operator.
6. Return to **Your servers** on the Gateway. Choose **Open**, review the policy and continue. Use **New session**, **Connect**, Chat, History search and Logs and webhooks as usual. Choose **Servers** to switch to a different server.

Repeat with a new token for each additional Outpost server. Each account on a hosted server pairs independently. You can use different email addresses on the server and the Gateway. The server reconnects at startup. Direct access continues when the Gateway is offline.

**Upgrading the earlier preview** requires upgrading both ends and pairing again. Remove old entries from **Your servers**. The new connector rejects saved bindings that lack explicit approval for remote access with the owner's permissions. Earlier consent to summaries or an existing terminal grants no new permissions. Existing recordings remain available.

## Connect a native app

Enter the Gateway’s public HTTPS address in the ordinary server field in Outpost Desktop (Windows, macOS or Linux) or the mobile app (Android or iOS). Use the web address, including its port if needed. The separate tunnel address is for paired servers.

The browser shows the account, paired servers and current recording policy. Choose **Connect app** to approve access. One app login covers all servers paired with that Gateway account.

- Desktop shows each paired server in **Servers**. The session picker searches across them and any direct connections. You can also choose **Outpost Desktop** from **Connect** in the browser.
- On a phone, tap the account at the bottom of **Sessions** to switch servers. Live alerts follow the selected server. **Stay signed in** remembers that selection.
- **Refresh** updates pairings and availability. For a new pairing or a changed policy, choose **Review access** to review it in the browser and refresh. An account without pairings offers **Pair a server**.
- **Sign out of Gateway** revokes the app login across those servers. Other accounts, the browser login and direct connections remain independent.

## One server for direct and remote access

```text
Direct client ────────────────────────────────┐
                                               ▼
Gateway client  → Gateway → pinned tunnel → Outpost server router → machines
                     │                          │
                     └─ optional audit          └─ local history index
```

The paired server initiates the tunnel. The arrows above show the direction of a client request.

- Both origins serve the normal SPA. A selected server uses the same paths, including `/?target=…`, `/chat`, `/logs` and `/terminal?target=…&session=…`. The Gateway adds sign-in, pairing, selection and the active audit policy. **Connect** offers the same web and Desktop terminals on both origins.
- The [server route table](../crates/outpost-server/src/routes/mod.rs) defines the application endpoints once. Direct requests and authenticated tunnel streams enter the same handlers. The Gateway uses the same route templates to admit traffic and name operations. New routes in this table inherit forwarding and audit metadata. A new socket protocol needs an explicit upgrade handler and an audit decision.
- The Gateway owns its accounts and selection policy. Account management, pairing, Desktop authorization, machine service registration and the admin console have separate routers. The tunnel exposes only the routes in that table. It cannot open arbitrary destinations or provide an inbound network listener.
- The paired server handles machine management, providers, proxies, sessions, terminal launches, Chat, files, logs, webhooks and History Search. Outbound machines still install from and connect directly to that server. For a local deployment, configure a reachable `OUTPOST_MACHINE_ORIGIN` before generating an outbound installation command remotely.
- Pairing never synchronizes a history archive, embedding model or index to the Gateway. Remote searches run on the selected server. Their queries and results pass through the Gateway like other requests to the server. The operator can see plaintext on both sides of the relay, even when auditing is off.

## Pairing and admission

The Gateway binds a single-use invitation to the issuing account and browser login. A new invitation supersedes the previous one. The token carries the tunnel address, public-key pins and a random secret. The Outpost server previews the destination over pinned TLS. On confirmation it verifies the preview again and exchanges the invitation for a server ID. It generates an independent reconnect credential and sends its digest for registration. Protect the saved credential in the server data directory. A lost registration reply can leave an offline entry. Remove that entry and pair again.

**Disconnect** on the paired server closes the link and forgets the local credential. **Remove server** on the Gateway revokes the credential and closes the active link. The server forgets the pairing when the Gateway rejects its next connection attempt, even if the server was offline during removal. Temporary outages and upgrade requirements preserve the pairing.

Changing a hosted account's password invalidates its saved pairing. The connector checks it on every new request and periodically while connected.

The selected ID is per browser tab. Every request to the selected server carries the server ID, policy revision and browser release. Fetch uses headers. WebSockets, EventSource, previews and downloads use a final `_outpost` query parameter that the Gateway removes. These values convey selection only. The pairing must belong to the signed-in Gateway account and the client must satisfy the version policy. When auditing is required, the account acknowledges each server’s notice once per policy revision. Other browsers and apps signed in to the same account share that acknowledgement. The selector refreshes stale policy without replaying the operation. Switching servers reloads the view and clears the previous server’s cached data. Outstanding saves remain bound to the original selection.

The [shared native client](../crates/outpost-client/src/workspace.rs) signs in once at the public origin through browser approval and PKCE. The token exchange and account refresh include the current directory. A direct login has no directory. The client uses the stable link `/?server=<id>` to distinguish servers when saving sessions, tabs and drafts. The link carries no credentials or policy revision. The app sends its bearer token, server ID, current revision and app version as headers on HTTP requests to that server, activity streams and terminal WebSocket handshakes, including resume. A browser handoff supplies only the intended account, server and session identifiers. The app obtains its own terminal grant.

The Gateway constructs a fresh request. It forwards the method, path, query, body and the small set of content and Chat authorization headers the server uses. Browser cookies and app bearer tokens stay at the Gateway. The connector supplies the paired owner and scopes each login to that pairing. A launch, resume, Chat file grant or signed preview cannot cross into another login, another pairing or a direct connection. Responses use controlled content types, download disposition and the standard preview sandbox. The paired server cannot set Gateway cookies or redirect the browser.

## Transport and versions

The [connector](../crates/outpost-server/src/gateway/transport.rs) uses an outbound WebSocket over TLS 1.3. It verifies the certificate chain, hostname and SHA-256 digest of the leaf certificate's DER SubjectPublicKeyInfo before sending credentials. The operator supplies the server certificate. Paired servers need no client certificates. Renewing with the same key preserves the pin. Optional `nextPin` includes a second pin in new invitations. Servers without the new pin need fresh pairing for a key change. Certificate expiry closes the tunnel.

Pairing and reconnection use `/v2/pair` and `/v2/tunnel`. Inside the tunnel the Gateway acts as the HTTP/2 client. Each request has an independent stream. Terminal and Chat use extended CONNECT for the ordinary WebSocket protocols. Files, installation output and live logs stream under flow control. Each direction uses a rolling 512 KiB window per stream to limit the data one transfer can queue ahead of keystrokes. Streams still share one TCP connection. A smaller window reduces latency under load at the cost of peak throughput on fast links with long round trips. Concurrency permits live through body completion. There is no Gateway-wide response size cap or whole-file transfer deadline. The normal endpoint limits still apply.

Both peers probe liveness. Replacing a link cancels traffic attached to the former connection. A fresh connection needs a readiness exchange. The connector backs off between retries. The Gateway never retries application writes. The terminal client can reconnect using its existing resume flow. It never replays unconfirmed keystrokes.

Browser terminal drops send 4 MiB parts over ordinary HTTP. The Outpost server holds the open machine stream, accepted offset and final receipt for about two minutes of inactivity. After a brief interruption the same tab retries only the outstanding part. Retries require the original login, pairing, target and session. If the terminal reattaches during upload, the completed file is available in Session files and the browser skips the paste. Closing the tab or restarting the server or machine service requires a fresh upload. Older machine services can receive files over the attached terminal instead. The server selects that transport before any bytes are sent. Those transfers require an uninterrupted connection.

Session files, including MCP publications, and Chat attachments support single byte ranges. A downloader can resume using `Range` and the snapshot ETag in `If-Range` while access remains valid. The file store seeks to the requested bytes. Each request passes through normal access and audit checks. The Gateway keeps no upload state or file copy.

The Gateway evaluates the paired Outpost release at tunnel connection and the browser or app release when it accesses a server. `minimumVersion` is inclusive. `"none"` still requires valid version declarations. Operator logs include version changes. These versions are self-reported. A policy change takes effect after a Gateway restart, which also requires fresh acknowledgement.

## Administrator control and failure semantics

Only the operator can choose `off` or `required`. Clients and connectors cannot turn off required recording. The [HTTP proxy](../crates/outpost-server/src/gateway/proxy.rs) and [socket relay](../crates/outpost-server/src/gateway/socket.rs) enforce the policy before forwarding. Direct access bypasses this layer. With auditing off, the relay skips recording and leaves the archive untouched.

| Remote traffic | Committed in required mode |
| --- | --- |
| Policy acknowledgement | Account, login, server ID and name, revision and notice digest before granting access |
| Server HTTP requests | Method and matched route template before dispatch. Status, declared length and available result counts before releasing the response |
| Chat socket | Connection start and end plus message direction, timing and size before forwarding |
| Terminal socket | Recording start before opening the broker, then session identity, display frames, input activity, transfer operations and end status |

HTTP lengths come from Content-Length. A missing value is recorded as zero. Streaming responses have a header event and remain subject to revocation during transfer. The event says nothing about how many bytes reached the browser. The metadata journal excludes raw URLs, cookies, credentials, HTTP bodies, Chat text, file contents and history queries or results. Visible terminal content is recorded separately and can contain all of these.

A required write must commit before its corresponding action. A journal failure latches the Gateway closed for remote operations and interrupts active streams. Repair the journal and restart to resume. Direct work, sign-out and revocation remain available. When the paired server has already received a request, a failed response commit cannot undo that operation. Check the result on the server before retrying a write.

### What a terminal recording proves

Each remote attachment has its own recording. The [socket audit layer](../crates/outpost-server/src/gateway/audit/socket.rs) reads the normal broker greeting for machine and session IDs and omits the resume credential. It records the restored screen, geometry, clear and ready events, and raw ANSI output bytes in order. Immediately available binary frames can share a commit while retaining their boundaries. Input records contain timing and byte counts. Hidden input text stays out of the archive. Echoed input and any visible secrets are part of the display.

The recording covers the screen stream released to a remote connection, including output caused by simultaneous local activity. It cannot attribute every command to a person, prove delivery to the display, or cover activity while no remote viewer is attached. A reconnect starts a fresh recording. A missing close event indicates an incomplete or uncertain ending. The player checks frame sequence, total count and display bytes before starting playback.

## Running the development build

Use an isolated lab with disposable accounts and synthetic histories. Both the operator and paired account have access to sensitive material. See the [test plan](GATEWAY-TEST-PLAN.md) before exposing the service.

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

Open the Gateway at `http://127.0.0.1:7300` and follow [the employee steps](#what-the-employee-does) with the chosen server at `http://127.0.0.1:6620` or `http://localhost:7301`.

The browser listener is restricted to loopback. **Never publish a development listener.** A public deployment needs an HTTPS origin and production configuration. Configure HTTPS ingress for browser WebSocket upgrades, streaming requests, unbuffered event streams and file sizes up to the server limit. Exclude signed paths, query strings and credentials from ingress logs. The token uses the hostname from `PUBLIC_APP_URL` and the port of `tunnelListen`. Route that port through to the Gateway without terminating TLS upstream. The optional `nextPin` uses unpadded base64url encoding of the SHA-256 digest described above.

Omitting `signupOpen` keeps registration closed. With closed registration, mail is optional and the password recovery UI is available when mail is configured. Set `signupOpen` to `true` to enable self-registration and verification. Production signup requires a mail provider. Development mode can return verification links directly to the caller.

### Open the Gateway admin console

The console is optional and disabled by default. To enable it, add `"adminListen": "127.0.0.1:7444"` as a top-level field in the file named by `OUTPOST_GATEWAY_CONFIG` and restart the Gateway.

The listener accepts only the literal IPv4 address `127.0.0.1`. A wildcard, another address, IPv6, a hostname or an occupied port stops startup. The public web listener, personal servers and tunnels have no admin routes. Keep the admin port out of the public ingress, reverse proxies and container port publishing.

1. Open `http://127.0.0.1:7444` on the Gateway host. The startup output lists the console URL and the path of a temporary `admin-*.token` file in the private Gateway data directory.
2. Read the file as the Gateway operator and paste its contents into **Admin token**. The token grants permission to edit policy and read the journal. It rotates on every restart. Treat it as a secret. The page keeps it in memory and sends it only to the admin listener. **Lock** or reload the page to clear the browser copy.
3. Open **Audit log** to search event metadata, or **Deep search** to look for text inside recordings. Both views show the result range and total. Choose 25, 50 or 100 rows, use the first or last page arrows, or enter a page number and press Enter. In the audit log, **Refresh** picks up new events and **Clear** resets all filters.
4. In **Settings**, edit the recording requirement, employee notice, minimum version or signup policy. Opening signup in production requires configured email delivery. **Save for restart** writes the operator configuration file. **Running now** continues to show the active settings. A stale save is rejected. Use **Reload settings** to read the latest saved values.
5. Restart the Gateway through its normal service manager. Check the running settings with the new token. Saving a change never interrupts active connections or switches the running policy.

The configuration must be a writable regular file in an operator-controlled directory for saves to succeed. On Unix the service account must own the file. Saves use a private temporary file and an atomic rename in the same directory. On Windows, restrict access to the configuration and service data directory with host ACLs. Manage the admin address, tunnel listener, TLS material, pins and journal location directly on the host.

When enabling audit for the first time from `{"mode":"off"}`, the console provisions `gateway/audit.sqlite` under the service data directory. For a separate protected volume, preconfigure the journal below. Disabling audit retains the configured database and notice under `audit.archive`. After restart the writer stays closed, and the console can still review that archive. Re-enabling requires the retained file to exist. The console cannot delete records or choose an arbitrary file.

### Search the audit log

- Type one or more words in **Search the audit log**. Each word must occur somewhere in the same event, in any order. Matching ignores case. For example, `alex download` finds downloads for a matching account. You can also paste an operation, login, machine or session ID from **Details**.
- Choose an event type or HTTP status range. **Terminal recordings** shows one entry per attachment. Choose **Ended** or **Live or interrupted** to filter by whether the journal has a closing record.
- Open **Filters** to narrow results by account, server or time. Both UTC minutes are inclusive. With **Terminal recordings**, the time range applies to when each attachment started.
- The journal saves the server name with the notice acknowledgement. Both searches can find recordings by that name after unpairing. Account details and any missing server names come from the current Gateway directory. Use the IDs in **Details** to distinguish reused names or find older entries without a saved name.

### Deep search

1. Enter a literal phrase of up to 256 characters. Narrow the scan by account, server or the UTC start time of the attachment. Choose **Search recordings**. The Gateway reads each recording through its last committed frame at the start of that recording's scan.
2. Watch the recording count and early matches. You can switch console tabs while the scan runs. **Stop search** keeps partial results. The console reports skipped recordings. Locking, leaving or reloading the console cancels the search and clears the results.
3. Each result highlights the phrase in context. **Opening** identifies restored screen content, including scrollback. Other positions show elapsed time in the recording. **Replay** pauses immediately after the matched text, even when a later redraw in the same frame erased it. Play or seek to continue.

Deep search reads printable text in stream order. It ignores case and ANSI formatting, treats runs of whitespace as a single space, and follows phrases across frame boundaries. Text assembled by moving the cursor to edit previously drawn cells may appear only in replay. The recorder stores no hidden keystrokes. Any secrets printed to the terminal can appear in excerpts.

The console holds match counts and frame boundaries for paging. The Gateway reads short batches and can scan a recording again to fetch another page. There is no persistent text index. Keep the console open for long searches.

### Record and replay a remote terminal

1. Enable **Require auditing** in the [Gateway admin console](#open-the-gateway-admin-console). Enter the employee notice, choose **Save for restart**, restart the Gateway and check **Running now**. The operator controls this requirement. No pairing or viewer can turn it off.
2. Start a terminal on the chosen Outpost server and [pair the server](#what-the-employee-does). Check the terminal recording disclosure before confirming.
3. In the Gateway browser, open that server, review the notice and select **Connect** beside the running session. Check the recording indicator. Type a command, resize the terminal and select **Close terminal**. This leaves the original terminal running.
4. In the admin console, choose **Audit log → Terminal recordings → Replay**. The initial screen is restored automatically. Use Space to play or pause, the arrow keys to jump five seconds, Home or End to jump to the boundaries, or drag the activity timeline. Playback speed ranges from 0.5× to 8×.
5. Teal bars measure output bytes per interval. Amber marks show intervals with remote input. Hover to inspect timestamps and byte counts. Playback reads bounded pages from the journal. Rewinding rebuilds the terminal from the initial snapshot, so seeking through a long recording can take time. Reopen a live or interrupted recording to see the latest committed frames.

### Exercise policy changes

Replace `minimumVersion` with an inclusive release such as `1.0.12` to enforce a minimum independently on the running personal server and the browser build. Both must declare a valid release even with `"none"`. Check the operator logs for the observed releases and admission decisions.

To require auditing, provision a dedicated, empty file on the protected audit volume. For a new lab, run the following as the Gateway service account. The command stops if the directory already exists. Preserve the existing journal on upgrades.

```sh
mkdir -m 0700 /lab/protected && (umask 077 && set -C && : > /lab/protected/gateway-audit.sqlite)
```

Provide an operator notice describing who reviews records and how long they are retained. Replace the complete `audit` setting and restart the Gateway.

```json
{
  "mode": "required",
  "database": "/lab/protected/gateway-audit.sqlite",
  "notice": "IT reviews these events and retains them for 30 days."
}
```

A restart invalidates previous acknowledgements. Review the notice again for each server. Required mode commits the acknowledgement before granting access, then records each server request before dispatch and each response before release. A failed commit blocks remote access until storage is repaired and the Gateway is restarted. Direct work, logout and revocation remain available. With auditing off the Gateway writes no audit events and leaves earlier records intact.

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
outpost-server --read-audit /lab/protected/gateway-audit.sqlite
outpost-server --read-audit /lab/protected/gateway-audit.sqlite --after 0 --limit 500
```

- An `acknowledgement` records the account, login, paired server and revision. Compare `noticeSha256` with the SHA-256 digest of the exact UTF-8 string in `audit.notice`. Keep copies of deployment policies if reviewers need the original wording.
- Match `request` and `response` by `operationId` across pages. Operations can overlap. A lone request can still be running or have an uncertain outcome. A committed response records the status and counts available before release. Delivery to the browser can still fail.
- The command exports metadata. For terminals it includes machine and session IDs, elapsed time and the close reason when available. It omits frame bodies. The SQLite file itself contains [sensitive screen recordings](#what-a-terminal-recording-proves). Anyone who can read the file can also read those contents. There is no automatic deletion.

The host administrator controls storage and can modify the database. File permissions alone cannot provide tamper evidence against that administrator. The operator manages encryption, backups, retention and monitoring of access to the journal itself.

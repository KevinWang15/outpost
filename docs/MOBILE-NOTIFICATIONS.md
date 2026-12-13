# Agent needs you on iPhone and Android

**Design proposal for the [mobile beta](MOBILE-APPS-ROADMAP.md).** Run one optional Rust relay at `https://outpost-notifications.zoco.cc` for official Outpost apps. Use it for our own deployment from day one. A self-hosted operator needs one revocable credential. Each user chooses which phones can receive alerts. Operators never need Apple, Firebase or manufacturer accounts. Push is unimplemented in 1.0.12.

**Android decision.** Keep the plain APK, add a Google build and pilot a separate [mainland China build](#mainland-china-pilot). A single Android push provider cannot cover every target phone. Before building the China integration, check vendor eligibility for the first physical test device.

```text
Enrolled machine ── activity ──► Outpost server ── outbound HTTPS ──► Outpost relay
                                      ▲                                  │
                           signed-in app requests              one registered route
                                      │                         APNs / FCM / JPush
                                      │                                  │
                                      └────────────── phone ◄────────────┘
```

The phone also contacts the relay directly to register, renew or revoke a subscription. The original Outpost server resolves an alert to its terminal. A private server needs outbound connectivity to send. A phone can receive the alert away from home yet still need a VPN to open the terminal.

## Foreground delivery today

The [phone UI](../mobile/README.md#agent-activity) already works without provider credentials. Desktop and both phone apps share [one Rust event reader](../crates/outpost-client/src/activity.rs) for the authenticated account stream at `GET /api/desktop/events`. Mobile refreshes the session catalogue at sign-in, resume and reconnect. Snapshots restore indicators silently. While the list shows working agents it also refreshes progress every 15 seconds. The open terminal receives richer status directly from its pane.

The machine writes a transition and the latest activity in one SQLite transaction. A change in blocking reason or completion ID counts even within the same state. Progress alone never creates an interruption. The server derives a stable occurrence ID from the owner, machine, session, persisted transition timestamp, state and reason. A repeated machine event cannot fan out twice while its log record exists.

After displaying a banner, the phone makes a best-effort authenticated `POST /api/desktop/events/{occurrenceId}/presented`. Repeating the receipt is safe. The server scopes it to one app login in `desktop_presentations` and removes it with the login or activity log entry. The receipt means that this phone displayed the alert. It cannot mark a turn read, approve a prompt or suppress delivery to another login. A silent list update sends no receipt. The existing terminal completion acknowledgement still uses the specific completion ID.

The push queue is future work. When implemented, check the login and occurrence against this table before each send, including after a reconnect. Keep the relay's random per-subscription notification ID separate from the internal occurrence ID. At provider handoff, persist the mapping on the deployment so the app can reconcile duplicate foreground callbacks. No receipt can recall a push already submitted to a provider.

## What the operator and user see

- **Operator.** We issue a random token per deployment through a small administrative CLI. Store it as the server secret `OUTPOST_PUSH_TOKEN`. Omit it to disable the relay. No provider accounts, public inbound routes or DNS changes for the operator. Rotation preserves the deployment ID. Revocation blocks sends and new registrations immediately at the relay.
- **User.** After a saved login, offer **Agent needs you** in Settings. Explain the delivery service and data shared, then request OS permission on opt-in. Show a per-account switch, per-session mute, **Send test alert** and the last confirmed test. A temporary login works without push.
- **Off or unavailable.** A server without a token makes no relay calls. A fresh app with no enabled account must skip relay registration and push SDK initialization. Keep desktop alerts, in-app activity and terminal access functional even if the relay is unreachable. Refresh **Needs you** on launch, resume and reconnect. Report permission, channel and network problems separately.

### When to interrupt

Keep the immediate Desktop alert for eligible sessions. Standalone local shells have no server route to a phone. The server delays a mobile alert for five seconds to give the user time to respond elsewhere.

| Event | Default after opt-in |
| --- | --- |
| Waiting for approval, an answer or sign-in | Alert once if still waiting and unseen |
| Other waiting state or agent error | Alert once if still current and unseen |
| Finished turn | Separate **Turn finished** switch, initially off |
| Bell, progress, output, idle, lost connection or unknown state | No push |

For attention alerts, show **Agent needs you** above **Open Outpost to review.** Give completions and tests their own fixed titles, **Turn finished** and **Outpost test alert**. Render translations from a small allowlist. Keep reasons such as **Needs approval** inside the authenticated app for the first release. Never forward log entries, prompts, terminal output, error details, user or session names, paths, server URLs or login credentials. The relay and providers still see delivery metadata such as destination, timing and event type. A China aggregator adds another party to disclose.

## Delivery by platform

**One delivery provider per installation, with separate subscriptions for each login.** Select it from the installed build, OS capability, user consent and successful registration. Language, IP address and SIM country are poor predictors. An accepted send or a missing acknowledgement must never trigger a second route. On a provider change, disable the old route and invalidate queued deliveries. Re-enroll each login with consent before resuming delivery.

| Build | Route | What to verify |
| --- | --- | --- |
| iPhone, including mainland China | Apple Push Notification service (APNs) | Stable App ID, entitlement, separate sandbox and production tokens, locked-device test |
| Android with Google services | Firebase Cloud Messaging (FCM) | Compatible Play services and actual FCM connectivity, including on the user's network |
| Mainland Android | JPush (极光推送) with approved manufacturer channels | Which system channel registered, notification category, quota and delivery with the Outpost process absent |
| Plain APK or no usable route | In-app **Needs you** and existing Desktop alerts | No provider dependency or remote registration |

**iPhone first.** Replace the [local bundle ID template](../mobile/ios/Outpost.pbxproj.in) for official builds with a stable ID. Provision Push Notifications and [register with APNs](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns) at launch for enabled installations. Use [topic-specific signing keys](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns) at the relay and visible alerts with bounded expiration. Check [Apple capability availability](https://developer.apple.com/help/account/reference/supported-capabilities-ios/) for the signing team.

**Android packaging.** Keep the [existing SDK-only APK](../mobile/android/build.sh) as the plain build. Add a thin Gradle wrapper for `google` and `china` flavors that package the same Cargo-built ARM64 library. Keep Firebase out of the China build and the China SDKs out of the Google build. Use one stable Android package and signing identity for interchangeable distribution builds, monotonic version codes and separate debug credentials. Clear obsolete registrations on flavor changes. Keep provider sending keys out of APKs. Only include the client configuration required by that flavor.

Request [notification permission on Android 13+](https://developer.android.com/develop/ui/compose/notifications/notification-permission). Check both the application switch and the notification channel. Use separate channels for requests and completions. Handle new intents and cold starts in the existing single-task activity. Suppress duplicate foreground banners. In the Google flavor disable [FCM auto-initialization and Analytics collection](https://firebase.google.com/docs/cloud-messaging/android/get-started?hl=en) before opt-in. Use [FCM HTTP v1](https://firebase.google.com/docs/cloud-messaging/send/v1-api) from the relay.

## Mainland China pilot

**Choose JPush as the first candidate to evaluate, conditional on vendor access and a privacy review.** It gives the relay a single API for multiple manufacturers. It also adds an external SDK and service. Outpost's publisher must still obtain the relevant manufacturer credentials, configure them with JPush and integrate the corresponding plugins. The operator of each self-hosted server has none of that work. If sharing manufacturer credentials or the SDK's data collection is unacceptable, use direct integrations for the approved manufacturers behind the same relay API.

### Which devices can we support?

[FCM has device prerequisites](https://firebase.google.com/docs/cloud-messaging/android/get-started) and [network requirements](https://firebase.google.com/docs/cloud-messaging/network-configuration). Moving the relay does not fix a phone that cannot reach Google. A successful foreground socket test also says little about a locked phone because [Android Doze restricts network access](https://developer.android.com/training/monitoring-device-state/doze-standby).

Use [JPush's manufacturer enrollment guide](https://docs.jiguang.cn/jpush/client/Android/android_3rd_param) as a screening checklist. Confirm current rules with each manufacturer before promising support.

| Manufacturer | Pilot decision |
| --- | --- |
| Huawei on Android with HMS | First candidate for a private APK. JPush lists individual registration and no mandatory store listing. Verify the package and signing certificate, then test [system notification messages](https://developer.huawei.com/consumer/cn/doc/HMScore-Guides/funtion-description-0000001050148080/). Native HarmonyOS NEXT support is a separate project. |
| HONOR | Evaluate independently. JPush lists enterprise registration without a mandatory listing. |
| Xiaomi / Redmi | Require an approved distribution path. [Xiaomi's policy](https://dev.mi.com/xiaomihyperos/documentation/detail?pId=2057) covers store review and approved private enterprise distribution. A sideloaded debug APK alone is insufficient. |
| OPPO and vivo | Plan for enterprise accounts and store listings. Enable each only after approval and tests on its own firmware. |
| Other or unapproved phones | Offer the explicitly labeled online-only option below if available. Otherwise show **In-app only**. |

### Private APK and release behavior

- **Private testing.** The current APK has no push SDK. Where no approved manufacturer channel is available, offer JPush’s own connection only with consent. Show **Online only · alerts may stop when Android suspends Outpost**. Require a successful test even for this mode. If background alerts are essential before vendor approval, separately evaluate [UnifiedPush with a self-hosted ntfy distributor](https://unifiedpush.org/users/distributors/) on a reachable network. It adds another app and needs its own battery and delivery tests. Keep it outside the initial relay.
- **System delivery.** Prefer a visible manufacturer notification that can be displayed without starting Outpost. A JPush registration ID alone cannot confirm a manufacturer channel. Check the vendor token, channel configuration and delivery evidence on supported firmware. [JPush routing](https://docs.jiguang.cn/jpush/practice/push_strategy) distinguishes its own connection from manufacturer delivery. OEM-only routing may require a paid tier. Verify commercial terms, [message category approvals and quotas](https://docs.jiguang.cn/jpush/client/Android/android_channel_id) for agent alerts. Never label them as calls or chat to gain priority. Avoid data-only pushes and a permanent background terminal connection.
- **Consent and reachability.** Follow the [SDK initialization guidance](https://docs.jiguang.cn/jpush/client/Android/android_faq) and [data collection controls](https://docs.jiguang.cn/jpush/client/jghgzy_a_i_h). Audit merged manifests and network traffic before consent. Review data flows, retention, SDK disclosures and hosting requirements before public distribution. Start with one relay hostname. Test phone-to-relay registration, deployment-to-relay requests and relay-to-provider delivery independently from mainland networks. Add regional infrastructure only if measurements justify it. Never silently send registrations to another region.
- **Diagnostics.** Show the provider, permission state, system channel if known, last successful registration and last test opened. A locked-phone test sends a verification alert after a short countdown. Distinguish **Sent to provider**, **Test opened**, **Online only** and **In-app only**. A completed test demonstrates that particular path at that time. Show a remediation for denied permission, blocked channels, unavailable services or unreachable relay.

## Who owns each decision

| Component | Responsibility |
| --- | --- |
| [Machine](../crates/outpost-machine/src/activity.rs) | Observe activity and persist transitions with stable occurrence IDs. No notification provider code. |
| [Server](../crates/outpost-server/src/logs/machines.rs) | Decide when and whom to alert. Own the queue, user preferences, access checks and alert-to-session mapping. |
| `crates/outpost-notifications` (proposed) | Standalone Axum binary with its own SQLite database. Own deployment credentials, device registrations, templates, quotas, deduplication and provider delivery. No terminal or machine access. |
| [Protocol](../crates/outpost-protocol/src) and [client](../crates/outpost-client/src) | Share typed notification requests and outcomes, registration flow, revocation and authenticated alert lookup. Isolate relay HTTP from the account client. |
| [Mobile](../mobile/src) | Shared Rust settings, account routing, pending taps and navigation. OS entry points supply permission, provider registration, foreground presentation and cold or warm taps. |

Use the existing [app login](../crates/outpost-server/src/routes/desktop.rs) and machine event stream. Push never attaches to a terminal, owns its geometry or keeps a background terminal socket open. No change to the terminal wire protocol is needed.

### Pairing one login on one phone

A deployment token can send alerts only to subscriptions that users grant to that deployment. Each saved login on each installation grants permission separately.

1. The signed-in app generates a random verifier and starts a pairing request at its server with a SHA-256 hash of the verifier. The server records the owner, login and pending request locally. It uses its deployment token to obtain a random, single-use pairing code from the relay, valid for five minutes. The relay binds the code to the hash. The server returns the code to the requesting login.
2. The phone exchanges that code **directly at the relay address built into the app** with its verifier, platform, environment and APNs token, FCM token or JPush registration ID. The relay verifies the hash before consuming the code. Use separate HTTP clients, no redirects and no credentials for the other origin. The relay binds a pending subscription to the issuing deployment. The relay returns a separate management secret and routing hint for this subscription. Store them in Keychain or Android Keystore-backed storage.
3. The relay sends one generic verification notification containing the routing hint and a fresh random challenge. Rate-limit attempts per destination. When the user taps, the app matches the hint to a local pending request and returns the challenge with the management secret to the relay. A copied device token alone cannot activate a subscription.
4. After verification, the relay issues a single-use receipt. The phone returns it to the original server under the same authenticated login. That server redeems it at the relay against the issuing deployment and pending request. Redemption activates the subscription. The server stores the resulting random subscription ID under the original login. The relay gets no Outpost account identifier. A second deployment gets a distinct subscription, even on the same phone.

Use one five-minute deadline for the whole exchange. Discard incomplete registrations at expiry. Only the relay can initiate verification. All deployment sends, including **Send test alert**, require an active subscription.

Scope every deployment lookup to the authenticated deployment and subscription. Store deployment and management secrets as hashes at the relay, encrypt provider tokens at rest and redact credentials, pairing codes and routing IDs from logs. Limit requests per deployment, subscription and destination. Allow deployment token rotation without re-pairing. A compromised deployment can still generate nuisance alerts for its subscribers, so users can revoke directly at the relay with their subscription's management secret. See [OWASP object authorization](https://owasp.org/API-Security/editions/2023/en/0xa1-broken-object-level-authorization/) and [resource limits](https://owasp.org/API-Security/editions/2023/en/0xa4-unrestricted-resource-consumption/).

On sign-out or opt-out, remove local navigation state and visible notifications immediately. Revoke the subscription, invalidate pending sends and retry offline revocations when reachable. Cap a renewable subscription lease at the login expiry. Replace a rotated device token through the authenticated phone path and verify a new destination before use. Disable push SDK registration when the last subscription is removed. A push already handed to a provider may still arrive.

### Delivery contract

The only send operation takes one subscription. The server authenticates with its deployment token over HTTPS. This example abbreviates the random IDs.

```http
POST /v1/notifications
Authorization: Bearer <deployment-token>
Content-Type: application/json

{
  "subscriptionId": "sub_Q8f2",
  "notificationId": "evt_V4g9",
  "event": "agent_needs_you",
  "ttlSeconds": 180
}
```

Allow only `agent_needs_you`, `turn_finished` and `test`. Reject unknown fields, raw device tokens, provider settings, arbitrary text, URLs, audiences and broadcasts. The relay chooses a fixed provider endpoint and application identity for the subscription. Give the phone only a subscription-specific random routing hint and the opaque notification ID alongside the template. The server checks the authenticated login against the subscription and notification on every lookup. Neither ID grants access.

- **Capture.** Reuse the persisted [machine transition](../crates/outpost-machine/src/db.rs) and [server occurrence ID](../crates/outpost-server/src/activity_bus.rs). Carry the [completion ID](../crates/outpost-protocol/src/activity.rs) and any future explicit request identity through [`MachineEvent::Activity`](../crates/outpost-protocol/src/machine.rs) for exact turn matching. If the agent supplies no new request identity or reason, coalesce the continuous wait. Never infer a question from arbitrary terminal output.
- **Queue.** Persist current attention and one pending delivery per owner, target, session, occurrence and subscription before advancing the machine cursor. Replay must be idempotent. Skip historical backlogs. Cancel superseded deliveries. Keep provider calls off the event reader and terminal paths.
- **Suppress.** Mark an occurrence seen when the user opens or interacts with a focused pane showing it at the live end. An unattended window, background tab or scrolled-back pane cannot suppress an alert. Scope [completion acknowledgements](../crates/outpost-client/src/panes/activity.rs) to the matching turn. Recheck current state, login, access, preferences and expiry before every send.
- **Deliver.** The Outpost server owns retries. Reuse the same random notification ID and reduce the remaining TTL on retries, with a five-minute maximum from the original event. The relay atomically reserves the deployment, subscription and notification ID before submission. Bind the record to the event and the original deadline. Reject a changed event and never extend the deadline. Only an explicit transient refusal releases the reservation for another attempt. Retain results for 24 hours.
- **Open.** Queue cold-start taps until the saved account is restored. Resolve the ID at the original authenticated server, recheck access and fetch live state. Ignore removed logins. Explain stale alerts, offer retry if unreachable and preserve drafts. A running terminal reflows when focused. A stopped one still requires **Start session**. No notification can send input or approve a request.

| Relay outcome | What the server does |
| --- | --- |
| Accepted or duplicate of an accepted request | Stop retrying. Only a phone acknowledgement confirms receipt. |
| Rate limited or explicitly refused for a transient reason | Respect the retry delay. Recheck the occurrence and original deadline before retrying with the same ID. |
| Timeout reaching the relay or submission still in progress | Retry with the same ID and remaining TTL after backoff. The relay returns the recorded outcome or reports that the original attempt is still in progress. |
| Provider outcome unknown, including a crash after submission | Keep the reservation and stop. A possible missed alert is preferable to duplicate prompts. Recover state from **Needs you**. |
| Expired, revoked or invalid subscription | Retire the subscription and clear pending deliveries. |
| Invalid deployment credential | Pause sending for the deployment. Surface a configuration error to its operator. |

## Rollout and acceptance tests

1. **Rust contract and fake provider.** Use a controlled clock. Test no-token startup, independent deployment tokens, cross-deployment rejection, stolen or replayed pairing codes, revoked logins, a disabled phone, quotas, stale taps and provider token rotation. Verify that neither logs nor provider payloads contain session data. Drop the provider response after acceptance and assert no second send. Reprocess a machine event page after a crash and suppress a request answered on Desktop within five seconds.
2. **iPhone and Google Android.** Test sandbox or development credentials separately from production. Exercise foreground, lock screen, process eviction, cold tap, two accounts, two machines and offline sign-out. A tap must reach the correct session, leave the approval pending and restore the desktop grid on handoff. Test relay outages independently of original-server outages.
3. **Mainland Android.** Run the same signed build on each target model without a VPN or always-on developer connection. Compare local Wi-Fi and cellular, with and without Google services where applicable. Test screen-off idle, OS process eviction, removal from recents, reboot and explicit force-stop separately. Record model, firmware, provider route, network, accepted time, observed display time, tap result, duplicates and misses. Verify recovery on manual launch after force-stop. Do not promise delivery while force-stopped.
4. **Release gate.** Require a real locked-device pass with the app process absent before advertising background delivery for a route. Expire an alert while the phone is offline, deny notification permission, exhaust the provider quota and switch providers. Verify that stale alerts cannot act on a session, desktop notifications keep working and **Needs you** still recovers outstanding work.

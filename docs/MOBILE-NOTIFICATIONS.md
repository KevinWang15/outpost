# Agent needs you on iPhone and Android

**Proposal for the [mobile beta](MOBILE-APPS-ROADMAP.md).** Keep the immediate Desktop alert. If you answer on your Mac, your phone stays quiet. If you walk away, the phone can alert you even when Outpost is closed. Tapping the alert opens the matching session and leaves the decision to you.

## What gets through

Offer **Agent needs you** after the first live session, with a **Send test alert** button in Settings. Enable it per saved account and phone, with a per-session mute. Ask for OS permission only when the user opts in. A temporary sign-in keeps working without a push subscription.

| Event | Suggested default after opt-in |
| --- | --- |
| Waiting for approval, an answer or sign-in | Alert if still waiting after 5 seconds |
| Other waiting state or agent error | Alert once if still current after 5 seconds |
| Finished turn | Separate **Turn finished** switch, initially off |
| Terminal bell, output, progress, idle or a transient disconnect | No push |

Use a fixed lock-screen message such as **Agent needs you** / **Open Outpost to review.** Offer a setting to show the reason, for example **Needs approval**. Never send a prompt, terminal text, error detail, machine or session name, file path, server address or login credential through the push service.

Keep a **Needs you** filter in Sessions. Refresh it on launch, resume and reconnect, including when permission is denied. A missed push must never hide outstanding work. Only sessions known to an Outpost server can send alerts. A standalone Desktop shell has no route to a phone.

## One decision in Rust

1. **Capture a change on the machine.** [Desktop](../desktop/native/workspace/mod.rs) already distinguishes waiting, errors, completions and bells. [SessionActivity](../crates/outpost-protocol/src/activity.rs) carries the reason and completion ID. Today [save_activity](../crates/outpost-machine/src/activity.rs) emits an event only when the state changes, and [MachineEvent::Activity](../crates/outpost-protocol/src/machine.rs) omits both fields. Add optional `blockedKind`, `completionId` and a stable occurrence ID to the event. Record a new occurrence for a different request or completion even within the same state. Ignore changing progress and repeat observations. Persist the activity and event together.
2. **Queue on the server.** The [machine already signals new events](../crates/outpost-machine/src/node.rs) without an attached viewer. In the [server event reader](../crates/outpost-server/src/logs/machines.rs), update the current attention state and pending deliveries in SQLite before advancing the machine cursor. Make replay idempotent by owner, target, session, occurrence and installation. Use the original occurrence time for expiry. Skip historical backlogs and supersede obsolete deliveries. Keep provider calls off the terminal and event-reader paths.
3. **Give the user time to respond.** Cancel queued alerts when work resumes, the request changes, the session is removed, or that occurrence was seen. Report a view when the user opens or interacts with a focused pane showing that event at the live end of the terminal. An unattended window, background tab or scrolled-back pane should not suppress the phone. Record views separately from [terminal focus](../mobile/src/live.rs). Receiving an alert must never resize a session. Seeing a prompt cannot approve it. Use the existing [completion acknowledgement](../crates/outpost-client/src/panes/activity.rs) only for the matching finished turn.
4. **Recheck before sending.** Validate the [app login](../crates/outpost-server/src/auth.rs), account access, device preferences and latest occurrence after the grace period and before each retry. Retry transient failures with backoff for up to five minutes, retire invalid registrations and replace tokens on rotation. A provider can still deliver an already submitted alert late or twice.
5. **Resolve taps safely.** Include only a random installation-specific routing hint and opaque alert ID alongside the fixed text. Queue the tap in the platform entry point until Rust restores the account. Use the saved server and authenticated client to resolve the ID and recheck access and current state. Never follow a server URL supplied in a push. Use the normal session screen so a running terminal reflows when the phone takes focus. Require **Start session** for a stopped process. Explain stale or unavailable events. Preserve the current draft. Never send input or approve from the lock screen.

## Delivery and self-hosting

Keep the policy and queue in `outpost-server`, the authenticated registration, view and lookup calls in `outpost-client`, and settings and navigation in `outpost-mobile`. The OS adapters handle permission, token changes, foreground presentation and taps. A background WebSocket is unnecessary.

**First private build.** Run a Rust worker alongside the server and send directly to Apple and Google with credentials for our own builds. The server must be awake and able to reach the provider. An outbound connection can deliver an alert from a private network. Opening the terminal still requires the phone to reach the original server, potentially over VPN. If unreachable, show a retry action.

**Official apps with independent servers.** Offer an optional Outpost relay using the same provider code. The app registers its device token directly with the relay and grants its server a revocable, rate-limited handle for one installation and login. Accept only predefined templates and opaque identifiers. The relay sees delivery metadata, including timing and destination, and has no terminal access. Never distribute the official provider credentials to self-hosted servers. Operators building their own apps can use their own credentials directly. With neither option configured, retain in-app status.

Bind each registration to the authenticated owner and login, platform, build environment and installation. Give it a renewable expiry bounded by login validity. On sign-out clear local routing and delivered notifications, revoke the registration and invalidate queued deliveries. If offline, retry revocation when reachable. A generic alert may still arrive before revocation or expiry. Drop taps for removed logins. Keep tokens, provider secrets and relay handles out of logs and source control.

## Platform work

- **iPhone.** Use [APNs registration](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns) and visible [alert pushes](https://developer.apple.com/documentation/usernotifications/sending-notification-requests-to-apns) with a short expiration and an opaque collapse ID. Add a stable bundle identifier and Push Notifications capability to a provisioned build. [Apple’s capability table](https://developer.apple.com/help/account/reference/supported-capabilities-ios/) excludes free Personal Teams. A development build can test against the APNs sandbox directly from Xcode. Keep sandbox and production registrations separate. Use the [Xcode project](../mobile/README.md) to provision the device build.
- **Android.** Add a thin Gradle packaging target for the Firebase Messaging SDK and the existing Rust library. Preserve a build without Google dependencies. Use [FCM HTTP v1](https://firebase.google.com/docs/cloud-messaging/send/v1-api), [visible notifications](https://firebase.google.com/docs/cloud-messaging/android/receive-messages) and separate channels for requests and completions. Handle both launch and new-intent taps. Request [notification permission on Android 13 and later](https://firebase.google.com/docs/cloud-messaging/android/get-started). If Google services are unavailable, make the limitation visible and keep in-app status working. Test other transports separately if those phones are a priority.

## First end-to-end test

Start with a fake provider and a controlled clock. Replay an event page across a restart, switch from approval to question while still waiting, answer on Desktop within five seconds, and revoke a login during retry. Verify the exact outgoing payload contains no user text. Exercise routing with `xcrun simctl push` and an Android test intent.

Then lock a real phone with the app closed, trigger a new approval on a different machine, and tap the notification. Verify the right session reflows to the phone, the request is still pending and returning focus to Desktop restores its grid. Repeat on both platforms with permission denied, two simultaneous sessions, token rotation, a lost connection, an offline sign-out and a stale tap after switching accounts. Refresh the full list even if the OS delivered only one alert.

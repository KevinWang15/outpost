# Outpost for iOS and Android

Both apps run the same Rust phone UI and terminal renderer. They connect to an existing Outpost server or [Gateway](../docs/GATEWAY.md#connect-a-native-app). Shells and agents run on the enrolled machine. Use **Preview terminal** from the sign-in screen to exercise rendering, gestures, search, copy and draft composition offline.

## Connect

Use the same release on the phone, server and machine. The phone, desktop and browser share one terminal grid. Each uses terminal protocol 2 with `mode=control` and reports its measured columns and rows. The focused viewer sets the size. Switching back to Desktop restores its dimensions. If no other viewer takes control, the machine keeps the last size.

**Server update needed** identifies a protocol mismatch before the server contacts the machine. Update the server and machine service, restart existing terminal processes when their work is saved, then tap **Try again**.

1. Type or paste your server or Gateway address into the field. Review the address before tapping **Continue**. Use HTTPS with a trusted certificate. An HTTP loopback address works for local development. On a physical phone, `localhost` refers to the phone.
2. Choose **Stay signed in** if desired. Approve the request in your browser and return to Outpost. A saved login uses iOS Keychain or an Android Keystore key and private encrypted app storage. The default is memory only. Signing out removes the current account on this phone and requests server revocation. Other logins remain available.
3. Use **Needs you** to find sessions waiting for your attention. Tap a session to open it, or swipe left and tap **Compose** to go straight to your draft. Tap **+** to choose a machine, name the session, browse or enter the working directory and select an installed tool. Enable **Create folder if missing** to make a new directory. **Create and start** launches the new session. To resume a stopped session, tap **Restart**.
4. The active terminal reflows to the available space at a default of 10.125 pt when you open it, rotate or show the keyboard. **Terminal preferences** previews each text size and the column count at the current width. While typing, the viewport follows the cursor vertically unless you scroll back. Pinch or tap **−** and **+** to zoom locally, then swipe to pan or read history. Tap the dimensions to fit the full grid again. The down arrow returns to live output without changing zoom.
5. Tap a live terminal to type directly with the system keyboard. Tap the keyboard icon in the toolbar for a full terminal keyboard. Backspace edits the remote prompt, even for text entered from another device. Return goes straight to the terminal. Use the clipboard button above the system keyboard to paste. If the program has not enabled bracketed paste, multiline clipboard text opens in Compose for review.
6. Tap **Compose** (pencil) for a local draft. Use the native selection handles and edit menu. Return adds a line. Dismiss the keyboard to save the draft or tap the send arrow to submit. Check the screen before resending any unconfirmed submission.
7. Use the search icon for **Find** with case, whole-word and regular-expression options. Hold a word to select it and drag either handle to adjust the range. Hold a web link to copy or open it. The copy icon also supports two-tap selection and copying the displayed grid. Tap an inline image to zoom or save it. The terminal key strip and its hardware shortcuts send input immediately.

If the connection drops, the phone keeps the last terminal screen visible and retries automatically. Tap **Retry now** to skip the wait. If retries stop, tap **Reconnect** to attach again or **Close** to return to Sessions. Reconnecting never starts a stopped tool.

In **Compose**, tap the microphone to dictate. The strip above the draft shows the latest words. Tap Stop to finish, or **Cancel** to discard the recording. The recognizer can also finish after a pause. The final text replaces the selection or goes at the cursor. Review and edit it before tapping Send.

**Terminal preferences → Dictation language** uses the device language by default. You can select English (US) or Mandarin (普通话). Dictation uses the device’s speech service and requires a supported offline language. Android requires Android 12 or later and an on-device recognizer. Outpost has no cloud fallback. It sends no microphone audio or partial transcripts to your server or Gateway.

Terminal drafts survive rotation, backgrounding, reconnects and switching sessions. **Stay signed in** also saves drafts and recent session identifiers in the same protected account store. Temporary logins keep both in memory. The server receives a flag while a draft is active so it can queue agent messages. Clearing the draft while offline clears that flag on reconnect. Signing out discards drafts for that account. Restoring a draft never sends it. App controls use the neutral Desktop palette. Terminal programs retain their original ANSI colors.

## Remote servers

**Sessions** combines all signed-in servers, including available servers paired through a Gateway. Each server’s sessions appear as soon as it responds. Refresh **Sessions** after pairing or removing a server. Signing out of that Gateway on this phone removes access to all of its servers.

Use the filter beside search to choose a server or machine. Tap the filter name to change it or **×** to clear it. **New session** defaults to the filtered machine. The switcher inside a terminal searches across servers without changing your search or scroll position in **Sessions**.

Tap the account at the bottom of **Sessions** to add or switch accounts, check **Server status**, manage a remote machine’s **Providers and proxies**, or change device settings. **Terminal preferences** controls text size, scrollback, dictation language and clipboard image quality.

Tap the terminal title to switch sessions or swipe horizontally on the bottom toolbar to revisit recent sessions. Switching preserves the reading position during this app run and leaves the remote process running. On wide screens, choose **… → Open in split view** and select another session. Each side has its own connection, keyboard controls and draft. Tap **×** on the second pane to close it. Narrowing the window also closes that viewer.

Tap **Chat** or **History** beside the account to use the selected server. Opening a session selects its server for new sessions, Chat and History Search. You can also choose another account or paired server.

- In **Chat**, open a session to read the conversation, send a prompt or respond to an approval request. Review the command, path or URL supplied by the agent before approving. A stopped agent requires **Start session**. Open an existing channel to read or post messages. Returning to Sessions closes the Chat connection. Unsent chat text stays in memory while you use the same server. If a send was interrupted, Outpost checks the conversation for a receipt when you return. It never resends automatically.
- In **History Search**, choose a search mode and role. A machine filter from Sessions also applies here. Changing machines clears the results and keeps your search text. Search uses the server’s existing index and highlights literal matches. Tap a result to jump to the matching message, read nearby messages or open its terminal. **Back** restores your place in the results.

| Task | On the phone |
| --- | --- |
| Change how the tool starts | Choose **Edit session** or **Fork session**. Search for a machine, provider or proxy by name. Swipe from the left edge to return to the form. Use the arrows above the keyboard to move between fields and **Done** to close it. **Launch settings** covers the conversation, delivery mode, provider, proxy, model, instructions, arguments, environment and MCP configuration. Editing also supports session JSON. |
| Prepare prompts | Open **Session TODO** to edit the scratch pad and pending prompts. **Add to draft** inserts a prompt in the composer. Review it before sending. Tap **Undo** to restore a removed prompt. Save edits to share them with other viewers. |
| Send an attachment | In **Session files**, choose **Upload file and paste path** or **Paste clipboard image**. The picker stages a private copy. The app uses Desktop’s compression settings for clipboard images. |
| Receive a file | Tap a shared file to preview it. Use the download button to save it to your device. Pinch or double-tap an image to zoom, then drag to pan. Swipe between previews. Small Markdown files are formatted. For a `.viz.html` chart, tap **Open visualization**. Other HTML and large text files use bounded text previews. Save PDFs and other unsupported formats to open them in a device app. |
| Remove shared files | Touch and hold a file to select it, then tap other files to include them. Tap the trash icon and confirm removal for all viewers. Cancelling keeps your selection. |
| Recover a connection | **Reconnect** reattaches to the existing process. Clearing shared output, stopping the tool and restarting it require confirmation and affect other viewers. |

Both keyboards have **Esc**, **Tab** and arrow keys. Tap the terminal icon above the system keyboard to switch to the full terminal keyboard. Tap the globe to switch back or the crossed-out keyboard to dismiss it.

On the terminal keyboard, tap **Ctrl** then **s** to send Ctrl+S, or **Alt** then **m** to send Alt+M. You can combine **Ctrl**, **Alt** and **Shift**. Each stays highlighted until you press a key or tap the modifier again. **123** opens numbers and symbols, with more symbols under **Shift**. **Fn** opens F1–F12, Home, End, Insert, Delete and paging keys. **ABC** returns to letters.

Swipe vertically to scroll. At live output, mouse-aware programs receive wheel events. Full-screen programs using alternate scroll receive cursor keys unless Compose is open. Shell history, search and selection scroll locally. Zooming in lets you pan the grid. With the terminal keyboard open, taps can click in mouse-aware programs and swipes can send wheel events even while zoomed in.

The phone opens the current screen and up to 500 recent scrollback rows. Scroll toward the top to load earlier lines. **Find** loads the available scrollback up to the limit in **Terminal preferences**. Both use the terminal history retained on the machine.

During a large burst, a direct connection that falls behind can catch up from a fresh screen. Once you load earlier lines, the phone keeps the expanded history and receives continuous output until you reconnect. Gateway connections always carry the full live stream for recording.

The apps are remote clients. Shells, coding tools and Outpost services run on the connected computers. Desktop owns local service management, direct SSH connections and window layouts.

## Agent activity

Open **Sessions** to see who is working, waiting for an answer, approval or sign-in, finished or in error. **Needs you** filters the list to waits, errors and unread completions. Both counts reflect your search and server or machine filter. Alerts cover all signed-in servers. Progress percentages appear when the agent reports them.

While a terminal is open, another session needing input or reporting an error gets a six-second banner over the header. Tap the banner to switch sessions with your draft preserved. Tap **×** to dismiss it and leave the request pending. The bell in **Sessions** opens **Notifications**. You can mute alerts or enable **Turn finished** and **Play sound**. Both options start off. Turning on sound previews the chime. Settings stay on this device.

By default, monitoring pauses when you leave the app. Enable **Device notifications** to keep listening for activity while the app can run in the background. The system receives only a generic attention or completion message. Returning to the app clears the notification and refreshes the session list. Alerts stop when the OS suspends or closes the app. The [local notification module](src/notifications.rs) uses the existing activity feed and device APIs. Push delivery remains a [proposal](../docs/MOBILE-NOTIFICATIONS.md).

## One Rust workspace

Start at the repository root. Native applications inherit the workspace version and share Cargo.lock, the emulator patch and one GPUI revision.

| Component | Responsibility |
| --- | --- |
| [outpost-protocol](../crates/outpost-protocol/src/terminal.rs) and [outpost-vt](../crates/outpost-vt/src) | Wire messages, validation, VT engine, checkpoints, image placement |
| [outpost-client](../crates/outpost-client/src) | Browser authorization, catalogue, account activity stream, session lifecycle and TODO, machine profiles, server health, ordered sockets, retries, rendering acknowledgements and remote files |
| [outpost-terminal-view](../crates/outpost-terminal-view/src) | Stream decoding, grid, search and drawing plans. The optional `paint` feature adds GPUI glyphs, cursors, images and keyboard and mouse encoding. |
| [outpost-native-ui](../crates/outpost-native-ui/src) | Desktop theme, agent marks, image compression and notification sound |
| [Desktop](../desktop/native) | Desktop workspace, saved accounts, local shells, SSH and server lifecycle |
| [outpost-mobile](src) | Viewport, replay, selection and search models. `client` adds account and live session state. `ui` adds both phones' GPUI screens, input and gestures. |
| [iOS](ios) | Rust executable, UIKit draft editor, native browser handoff, Keychain, document picker, clipboard and app bundle. Also supports a Mac preview window. |
| [Android](android) | Rust library, NativeActivity, EditText draft editor, IME occlusion, browser intent, system document picker, clipboard and Keystore. `gpui_android` provides the render loop, window, input and Java bridge from the same GPUI revision as iOS. |

### Terminal input and text editing

[Direct typing](src/ui/direct.rs) uses GPUI’s input handler. Only uncommitted IME text lives locally. The remote program owns the line and cursor, so a Backspace still has to cross the wire when the phone has no text. [SwiftTerm](https://github.com/migueldeicaza/SwiftTerm/blob/main/Sources/SwiftTerm/iOS/iOSTerminalView.swift#L3387) and [Termux](https://github.com/termux/termux-app/blob/master/terminal-view/src/main/java/com/termux/view/TerminalView.java#L332) handle this same case. Outpost uses the shared terminal key encoder and bracketed paste implementation.

[Text fields](src/ui/field.rs) share their values and validation with the GPUI preview. On phones, [UIKit](ios/Editor.m) and [Android](android/Editor.java) handle the caret, selection handles, edit menu, undo and IME composition. Search and the server address use a native field from the first tap. In scrolling forms, tapping a row opens the system editor there. The other rows stay scrollable and secrets stay masked.

The [Rust editor bridge](src/ui/editor.rs) positions one native control over the active field and clips it to its scrolling container. Moving or resizing the field preserves selection and undo history. Rust seeds the text when the field changes or the app explicitly replaces its value. Search and forms receive committed edits. Compose tracks the draft separately and checks for uncommitted text before sending.

[Dictation](src/ui/dictation.rs) accepts a backend that starts, finishes or cancels one recognition request. The backend owns microphone access. It reports progress, provisional words and a single result using the request ID. Closing Compose invalidates the request before cancelling it. The [iOS](ios/Dictation.m) and [Android](android/Dictation.java) adapters use on-device recognition. A future cloud provider can use the same commands and events with its own capture and consent flow.

[The phone](src/live.rs) requests its first grid immediately. Later changes settle for 120 ms before resizing the remote terminal. At the same width, changes of up to three rows (at most one eighth of the grid) stay local. [The viewport](src/viewport.rs) uses spare space above the grid or tightens the line spacing while keeping the bottom row aligned. The dictation strip borrows space only from this local view.

## Preview in a browser

Run the shared Rust phone UI in a local browser with WebGPU or WebGL 2. The sample screens work without a mobile SDK, account or server. From the repository root, prepare the tools once and start the preview.

```sh
npm ci
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --locked --version 0.2.130
npm run dev:mobile
```

The command opens [the mobile preview](http://127.0.0.1:5180/) on loopback. Use `npm run dev:mobile -- --no-open` to start it without launching a browser. The CLI version must match `wasm-bindgen` in `Cargo.lock`. The launcher prints the matching install command if needed.

Choose **Live server** to connect to an Outpost instance at `http://127.0.0.1:6620`. To start directly in live mode with another server or Gateway, use `npm run dev:mobile -- --server https://outpost.example.org`. The address must be a single HTTPS origin or loopback HTTP. The process running Vite must be able to reach it. In WSL, Windows and Linux may have separate loopback addresses.

- Tap **Continue**. The phone opens Outpost's web sign-in and approval pages in a full-screen iframe. Sign in if prompted, then choose **Connect app** or **Cancel** to return to the app. **Done** closes the browser without deciding. **Stay signed in** saves the app login in this tab's session storage across rebuilds. Sign out to revoke it.
- Live input, uploads and session changes take effect on the selected server. [Sample sessions](src/sample.rs) in the other starting screens use a [local echo](src/web.rs) and sample dictation. Live mode has no simulated microphone.
- The browser runs the shared Rust client, including authorization, requests, event streaming, terminal reconnects and file transfers. [Browser device hooks](web/device.rs) handle storage, link handoff and the file picker. The [loopback proxy](../scripts/mobile-proxy.mjs) forwards API calls and terminal sockets to the configured origin. It keeps the preview's web sign-in cookie in memory for up to ten minutes and strips unrelated localhost cookies. Native builds use the phone's APIs and connect directly.

Choose a starting screen, set a phone size and rotate or resize it while interacting with the app. Bookmark the URL to return to that combination. Saving Rust changes in [the mobile UI](src/ui) or shared client and terminal crates rebuilds the WASM module and reloads the page. Reloading returns to the selected starting screen and size. Restart the command after changing dependencies or build settings.

Use the left mouse button like a finger. In Sessions, pull down from the top of the list and release to refresh. Drag back up before releasing to cancel. In settings, session actions, TODO and the file list, drag right from the left edge to go back one level. The terminal and zoomable images keep their own pan gestures. Drag down in the terminal to read earlier output, drag up to return, or release while moving to fling. A tap stops a fling. The mouse wheel also works.

Tap a terminal or text field to bring up the simulated system keyboard. Click the keys or type on your computer. The footer's **Auto keyboard** menu lets you switch to a compact or tall keyboard while editing, or select **Hardware only** to hide it. Outpost's terminal keyboard remains available separately. The preview reports the space covered by the system keyboard through GPUI's keyboard inset so the shared layout responds to changes in height and orientation.

With the preview running and Playwright Chromium installed, use `node --test scripts/mobile-preview.test.mjs` to check gestures, keyboard input and bilingual draft layout across phone sizes and orientations. Set `OUTPOST_TEST_SCREENSHOTS=target/mobile-checks` to save the five draft screenshots.

For the live smoke test, build the local test binaries with `cargo build --locked -p outpost-server -p outpost-machine --bins`. Run `node --import tsx tests/browser/server.ts` and `npm run dev:mobile -- --server http://127.0.0.1:4179 --no-open` in separate terminals. Then run `MOBILE_LIVE_TEST=1 node --test scripts/mobile-preview.test.mjs`. This creates a session with a fixture coding tool on the disposable server. It tests a healthy wake, an unresponsive connection, clearing a draft during reconnect and restarting a stopped session. Check native fonts, keyboard behavior, microphone, OS pickers and app lifecycle on a device.

The preview is a development tool only. Its [launcher](../scripts/mobile-preview.mjs) builds the `phone` binary for WebAssembly with the `web-preview` feature, using the same GPUI revision and Cargo.lock as the native clients. Native builds and the public web client do not include the preview.

## Run on an Apple Silicon Mac

Install Xcode, complete its first launch and install an iOS simulator runtime. The launcher uses the selected `DEVELOPER_DIR` or the standard Xcode location. Both mobile scripts select rustup's Cargo and rustc together. Override the default toolchain via `OUTPOST_RUST_TOOLCHAIN`.

```sh
rustup toolchain install 1.99.1 --profile minimal
rustup target add --toolchain 1.99.1 aarch64-apple-ios-sim aarch64-apple-ios
export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
xcrun simctl list devices available
SIMULATOR_UDID="your-iPhone-UDID" mobile/ios/build.sh run
```

Use a simulator UDID from the list, or omit the variable for one booted simulator. The script installs and launches `dev.outpost.ios`. Use `mobile/ios/build.sh sim` to build only. Only the simulator build embeds the local Keychain entitlement.

On macOS, `cargo run --locked -p outpost-mobile --features ios --bin outpost-ios -- --preview` opens the offline viewer in a window. Use `--wide` for a 180-column recording or `--compose` to open the editor.

## Install on an iPhone

After the toolchain setup above, [pair the iPhone in Xcode](https://developer.apple.com/documentation/xcode/managing-your-simulated-and-physical-devices-in-device-hub) and enable Developer Mode on the phone. Run these commands from the workspace root.

```sh
mobile/ios/build.sh project
open target/iphone-install/Outpost.xcodeproj
```

Choose the **Outpost** target, open **Signing & Capabilities**, leave automatic signing enabled and select your team. Select the paired iPhone as the destination and press **⌘R**. [Apple's device guide](https://developer.apple.com/documentation/xcode/running-your-app-on-simulated-or-physical-devices) covers account setup and provisioning.

After a Rust change, rerun `mobile/ios/build.sh project` before pressing **⌘R**. The command refreshes the binary, icons and app metadata. It creates the Xcode project only if absent, so the signing team and bundle ID stay local. If you delete the Cargo target directory, select the same team and restore the previous bundle ID in Xcode to update an existing installation.

If **Message the agent** appears but the software keyboard stays hidden during device testing, close **Show iPhone Screen** in Device Hub on the Mac. Tap the draft again on the phone.

The `device` command builds an unprovisioned bundle for packaging. Install the product signed by Xcode. The [project template](ios/Outpost.pbxproj.in) declares the staged binary as `$(EXECUTABLE_PATH)` so Xcode signs it after staging. A Copy Files phase can overwrite a signed executable on the second build without triggering signing. When changing this project, run twice without cleaning and verify both builds on a paired phone.

## Run on Android

Use a JDK 17 or later, Python 3, zip, rustup and the Android SDK. Set `ANDROID_HOME` and `JAVA_HOME` if needed. On macOS the script also checks the default Android Studio locations.

```sh
rustup toolchain install 1.99.1 --profile minimal
rustup target add --toolchain 1.99.1 aarch64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
sdkmanager "platform-tools" "platforms;android-35" "build-tools;36.0.0" "ndk;30.0.16248370"
adb devices
ANDROID_SERIAL="your-serial" mobile/android/build.sh run
```

The script uses the NDK at `$ANDROID_NDK_HOME` or the version above. It packages the pinned platform's Java and emoji assets, strips the packaged copy of the library, signs and verifies `target/android/Outpost.apk` with a local debug key. Omit `run` to build only. Use a Vulkan-capable device or emulator. The minimum SDK is 28. To test a development server on the host's loopback port, use `adb reverse tcp:PORT tcp:PORT` on the selected emulator and enter `http://127.0.0.1:PORT`. Remove the forwarding after testing.

ARM64 is the default. For an x86_64 emulator, install the corresponding Rust target and select its ABI. The emulator build writes `target/android/Outpost-x86_64.apk`.

```sh
rustup target add --toolchain 1.99.1 x86_64-linux-android
ANDROID_SERIAL=emulator-5554 OUTPOST_ANDROID_ABI=x86_64 mobile/android/build.sh run
```

For software-only emulation, start with one virtual CPU and enable software Vulkan. If Android itself reports input timeouts, let first boot finish before testing. Use a physical phone to evaluate typing latency and frame rate.

Android creates a new native event loop for each Activity. GPUI's `gpui_android` backend forwards input and surfaces to one GPUI render thread for the lifetime of the process. Only the current Activity can detach its surface. When Android replaces it, the existing phone view mounts a new native editor from the current draft.

## Verify

On a disposable Android emulator, install the APK and run the [lifecycle test](android/test-lifecycle.sh) with `ANDROID_SERIAL=emulator-5554 mobile/android/test-lifecycle.sh` (use the serial from `adb devices`). It replaces the Activity three times and checks that Outpost resumes in the original process and regains input focus each time. To check the UI, start in **Preview terminal** with a draft in **Compose**. After the test, edit the draft, dismiss the keyboard and switch between 42 and 180 columns. The draft should survive and the layout should update immediately.

```sh
cargo test --locked --lib -p outpost-client -p outpost-mobile -p outpost-terminal-view -p outpost-vt --features outpost-mobile/ui
cargo build --locked -p outpost-machine --bin outpost-terminal
cargo test --locked -p outpost-server --test phase5_integration live_rust_server

# macOS with Metal or Linux with Vulkan
mkdir -p target/mobile-checks
OUTPOST_TEST_SCREENSHOTS="$PWD/target/mobile-checks" \
  cargo test --locked -p outpost-mobile --features ui-tests --test renderer
```

The manual CI **mobile** suite runs portable tests and builds both iOS bundles and the Android APK. On both platforms, check 42- and 180-column replay, Unicode and inline images, Pinyin composition, keyboard occlusion, rotation, copy and paste, a stopped session and a live reconnect. Before distribution, run the following checks on each device family with a disposable remote session.

- Type `abc` on Desktop without pressing Return. On the phone, tap the terminal, press Backspace three times and type a word. Check that Desktop sees the new word exactly once and that it stays on the same line until Return.
- In Sessions, double-tap a word in Search, cut and paste it, dismiss the keyboard and reopen it. Confirm the query and results survive. Try a Chinese IME and check that choosing a candidate updates the results.
- In New session, move between Name and Working directory, then scroll with the keyboard open. Check that Done keeps both values and hides the keyboard. Repeat in the multiline TODO scratch pad.
- In Compose, select text and replace it with Paste from the system menu. Check newline, undo, emoji and marked input. Verify that only Send submits the draft.
- Dictate into a selection, cancel, retry and stop. Check denied permissions, a missing language, backgrounding, a session change during recognition and speech with networking disabled.
- Switch keyboards and toggle the suggestion row. Watch the reported dimensions on Desktop and check the phone’s bottom edge. Rotate the phone and check that the final size takes effect.
- Swipe in a shell with scrollback and in a full-screen editor with mouse reporting. Check both directions, zoom and selection. Confirm that scrolling back to the prompt never changes the command line.
- Keep a draft open, change sessions and accounts, then return. Check sign-out and cold launch with one temporary and one remembered login.
- Browse a folder, create and fork a session, edit its launch settings and cancel a restart. Check the terminal on Desktop after reconnecting.
- Edit a TODO on Desktop while it is open on the phone. Check for a conflict before saving. Confirm that **Add to draft** does not submit a prompt.
- Cancel the system picker, upload a file, paste a screenshot and save a published file. Check file contents and verify that only the intended remote terminal receives a path.
- Trigger a request in a second session. Verify the banner opens that session, then background and resume the app. Check that old events are not replayed.

The [roadmap](../docs/MOBILE-APPS-ROADMAP.md) tracks beta and release work.

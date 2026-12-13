# Outpost for iOS and Android

Both apps run the same Rust phone UI and terminal renderer. They connect to an existing Outpost server. Shells and agents run on the enrolled machine. Use **Preview terminal** from the sign-in screen to exercise rendering, gestures, search, copy and draft composition offline.

## Connect

Use the same release on the phone, server and machine. The phone, desktop and browser share one terminal grid. Each uses terminal protocol 2 with `mode=control` and reports its measured columns and rows. The focused viewer sets the size. Switching back to Desktop restores its dimensions. If no other viewer takes control, the machine keeps the last size.

**Server update needed** identifies a protocol mismatch before the server contacts the machine. Update the server and machine service, restart existing terminal processes when their work is saved, then tap **Try again**.

1. Enter the server address. Use HTTPS with a trusted certificate. An HTTP loopback address works for local development. On a physical phone, `localhost` refers to the phone.
2. Choose **Stay signed in** if desired. Approve the request in your browser and return to Outpost. A saved login uses iOS Keychain or an Android Keystore key and private encrypted app storage. The default is memory only. Signing out clears local access and requests server revocation.
3. Open a session or tap **+** to choose a machine, enter a name and an existing working directory, and select an installed tool. **Create and start** launches the new session. Existing stopped sessions require **Start session**.
4. The active terminal reflows to the available space at 10.125 pt when you open it, rotate or show the keyboard. Pinch or tap **−** and **+** to zoom locally, then swipe to pan or read history. Tap the dimensions to fit the full grid again. The down arrow returns to live output without changing zoom.
5. Tap the terminal or **Compose** to open the keyboard and write a local draft. Use the paste button to insert clipboard text. Dismiss the keyboard to keep the draft, or tap the send arrow to submit. Check the screen before resending any unconfirmed submission.
6. Use the search icon to navigate matches. The copy icon opens selection mode. Tap a word, then a second word to extend the range. Copy the selection or the displayed grid. The terminal key strip and its hardware shortcuts send input immediately.

Drafts survive rotation, backgrounding and navigation between sessions while the app process lives. Signing out or ending the process discards them. App controls use the neutral Desktop palette. Terminal programs retain their original ANSI colors.

## One Rust workspace

Start at the repository root. Native applications inherit the workspace version and share Cargo.lock, the emulator patch and one GPUI revision.

| Component | Responsibility |
| --- | --- |
| [outpost-protocol](../crates/outpost-protocol/src/terminal.rs) and [outpost-vt](../crates/outpost-vt/src) | Wire messages, validation, VT engine, checkpoints, image placement |
| [outpost-client](../crates/outpost-client/src) | Browser authorization, catalogue, creation and launch, ordered sockets, retries, rendering acknowledgements, remote files |
| [outpost-terminal-view](../crates/outpost-terminal-view/src) | Stream decoding, grid, search and drawing plans. The optional `paint` feature adds GPUI glyphs, cursors, images and keyboard encoding. |
| [outpost-native-ui](../crates/outpost-native-ui/src) | Desktop theme and agent marks |
| [Desktop](../desktop/native) | Desktop workspace, saved accounts, local shells, SSH and server lifecycle |
| [outpost-mobile](src) | Viewport, replay, selection and search models. `client` adds account and live session state. `ui` adds both phones' GPUI screens, input and gestures. |
| [iOS](ios) | Rust executable, native browser handoff, Keychain and app bundle. Also supports a Mac preview window. |
| [Android](android) | ARM64 Rust library, NativeActivity, IME occlusion, browser intent and Keystore. Two small [re-exports](android/compat) map the package names used by the pinned gpui-mobile backend to the workspace GPUI and WGPU crates. |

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

## Run on ARM64 Android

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

## Verify

```sh
cargo test --locked --lib -p outpost-client -p outpost-mobile -p outpost-terminal-view -p outpost-vt --features outpost-mobile/client
cargo build --locked -p outpost-machine --bin outpost-terminal
cargo test --locked -p outpost-server --test phase5_integration live_rust_server

# macOS with Metal
mkdir -p target/mobile-checks
OUTPOST_TEST_SCREENSHOTS="$PWD/target/mobile-checks" \
  cargo test --locked -p outpost-mobile --features ui-tests --test renderer
```

The manual CI **mobile** suite runs portable tests and builds both iOS bundles and the Android APK. On both platforms, check 42- and 180-column replay, Unicode and inline images, Pinyin composition, keyboard occlusion, rotation, copy and paste, a stopped session and a live reconnect. Verify on physical hardware before distribution. The [roadmap](../docs/MOBILE-APPS-ROADMAP.md) tracks beta and release work.

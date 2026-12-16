#!/usr/bin/env bash
# Run on a disposable emulator with the APK installed. Keep the process alive
# so a second NativeActivity exercises the existing GPUI dispatcher.
set -euo pipefail
: "${ANDROID_SERIAL:?Set ANDROID_SERIAL to the test emulator}"
export PATH="${ANDROID_HOME:-$HOME/Library/Android/sdk}/platform-tools:$PATH"
[[ "$(adb shell getprop ro.kernel.qemu)" == 1 ]] || { echo "Use a test emulator" >&2; exit 1; }

package=dev.outpost.android
component="$package/.OutpostActivity"
adb shell am start -W -n "$component"
pid="$(adb shell pidof "$package")"

# A resumed Activity may still be waiting for its surface or covered by
# a system dialog. Let the window manager finish handing input to the app.
wait_for_focus() {
    for _ in {1..10}; do
        if adb shell dumpsys window displays | grep 'mCurrentFocus=' | grep -F " $package/"; then
            return 0
        fi
        sleep 0.3
    done
    return 1
}

for pass in 1 2 3; do
    # A hot launch only brings the current Activity forward. A cold launch
    # starts another process. Neither would reproduce the bug.
    result="$(adb shell am start -W --activity-clear-task -n "$component")"
    echo "$result"
    if ! grep -q 'LaunchState: WARM' <<<"$result" ||
       [[ "$(adb shell pidof "$package")" != "$pid" ]] ||
       ! adb shell dumpsys activity activities | grep -E '(topResumedActivity|mResumedActivity)' | grep -F "$component" ||
       ! wait_for_focus; then
        echo "Activity recreation $pass failed (original PID $pid)" >&2
        exit 1
    fi
done

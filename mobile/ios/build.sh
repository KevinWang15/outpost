#!/usr/bin/env bash
# Build the same Rust binary for an Apple Silicon simulator or iPhone.
set -euo pipefail
cd "$(dirname "$0")/../.."

mode="${1:-sim}"
case "$mode" in
    sim|run) target=aarch64-apple-ios-sim; sdk=iphonesimulator ;;
    device|project) target=aarch64-apple-ios; sdk=iphoneos ;;
    *) echo 'Usage: mobile/ios/build.sh [sim|run|device|project]' >&2; exit 2 ;;
esac

# Pick matching cargo + rustc even if Homebrew's native rustc comes first.
toolchain="${OUTPOST_RUST_TOOLCHAIN:-1.99.1}"
rustc="$(rustup which --toolchain "$toolchain" rustc)"
export PATH="$(dirname "$rustc"):$PATH"
if [[ -z "${DEVELOPER_DIR:-}" && -d /Applications/Xcode.app ]]; then
    export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
fi
# A shell can export the Command Line Tools macOS SDK. Let rustc select
# the SDK for each target, including host-side build scripts.
unset SDKROOT
xcrun --sdk "$sdk" --show-sdk-path >/dev/null
export IPHONEOS_DEPLOYMENT_TARGET=15.0
metadata="$(cargo metadata --no-deps --locked --format-version 1)"
version="$(python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="outpost-mobile"))' <<<"$metadata")"
target_dir="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' <<<"$metadata")"
build="$target_dir/$target/debug"
args=(--locked --target "$target" -p outpost-mobile --features ios --bin outpost-ios)
if [[ "$sdk" == iphonesimulator ]]; then
    # Simulator securityd reads the embedded entitlement section. Setting
    # host macOS Keychain entitlements on the ad hoc signature breaks launch.
    cargo rustc "${args[@]}" -- -C "link-arg=-Wl,-sectcreate,__TEXT,__entitlements,$PWD/mobile/ios/Simulator.entitlements"
else
    cargo build "${args[@]}"
fi

app="$build/Outpost.app"
mkdir -p "$app"
install -m 755 "$build/outpost-ios" "$app/Outpost"
sed "s/@VERSION@/$version/g" mobile/ios/Info.plist > "$app/Info.plist"
plutil -lint "$app/Info.plist"
# The native icon is opaque and square. iOS supplies the rounded mask.
sips -z 180 180 mobile/ios/AppIcon.png --out "$app/AppIcon60x60@3x.png" >/dev/null
sips -z 120 120 mobile/ios/AppIcon.png --out "$app/AppIcon60x60@2x.png" >/dev/null

if [[ "$mode" == project ]]; then
    # Keep local signing settings out of source control. Xcode must know the
    # Rust binary is EXECUTABLE_PATH so incremental builds sign after staging.
    folder="$target_dir/iphone-install"
    project="$folder/Outpost.xcodeproj"
    mkdir -p "$project"
    if [[ ! -f "$project/project.pbxproj" ]]; then
        suffix="$(python3 -c 'import secrets; print(secrets.token_hex(5))')"
        sed "s/@SUFFIX@/$suffix/g" mobile/ios/Outpost.pbxproj.in > "$project/project.pbxproj"
    fi
    plutil -lint "$project/project.pbxproj"
    python3 - "$app/Info.plist" "$folder/Info.plist" <<'PY'
import plistlib, sys
from pathlib import Path
info = plistlib.loads(Path(sys.argv[1]).read_bytes())
info.update(CFBundleIdentifier='$(PRODUCT_BUNDLE_IDENTIFIER)',
            CFBundleExecutable='$(EXECUTABLE_NAME)', CFBundleName='$(PRODUCT_NAME)')
for key in ('MinimumOSVersion', 'UIDeviceFamily'):
    info.pop(key, None)  # Supplied by Xcode's target settings.
Path(sys.argv[2]).write_bytes(plistlib.dumps(info))
PY
    echo "Open $project, select your team and iPhone, then choose Product > Run."
    exit 0
elif [[ "$mode" == device ]]; then
    echo "Built iPhone bundle without provisioning at $app"
    exit 0
fi
codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "Built simulator bundle at $app"
if [[ "$mode" == run ]]; then
    device="${SIMULATOR_UDID:-booted}"
    xcrun simctl bootstatus "$device" -b
    xcrun simctl install "$device" "$app"
    xcrun simctl launch --terminate-running-process "$device" dev.outpost.ios
fi

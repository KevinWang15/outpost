#!/usr/bin/env bash
# Assemble a local debug APK with the Android SDK. Cargo owns all dependency versions.
set -euo pipefail
cd "$(dirname "$0")/../.."
mode="${1:-build}"
case "$mode" in build|run) ;; *) echo 'Usage: mobile/android/build.sh [build|run]' >&2; exit 2 ;; esac

toolchain="${OUTPOST_RUST_TOOLCHAIN:-1.99.1}"
export PATH="$(dirname "$(rustup which --toolchain "$toolchain" rustc)"):$PATH"
export ANDROID_HOME="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/30.0.16248370}"
if [[ -z "${JAVA_HOME:-}" ]]; then
    for studio in "$HOME/Applications/Android Studio.app" "/Applications/Android Studio.app"; do
        if [[ -x "$studio/Contents/jbr/Contents/Home/bin/javac" ]]; then
            export JAVA_HOME="$studio/Contents/jbr/Contents/Home"
            break
        fi
    done
fi
export PATH="${JAVA_HOME:+$JAVA_HOME/bin:}$ANDROID_HOME/build-tools/${ANDROID_BUILD_TOOLS:-36.0.0}:$ANDROID_HOME/platform-tools:$PATH"
android="$ANDROID_HOME/platforms/android-35/android.jar"
src="$PWD/mobile/android"
abi=arm64-v8a
min_sdk=28
cargo ndk -t "$abi" --platform "$min_sdk" build --locked -p outpost-android
metadata="$(cargo metadata --locked --format-version 1 --filter-platform aarch64-linux-android)"
query() { python3 -c "import json,sys; data=json.load(sys.stdin); print($1)" <<<"$metadata"; }
target="$(query "data['target_directory']")"
version="$(query "next(p['version'] for p in data['packages'] if p['name']=='outpost-android')")"
platform="$(dirname "$(query "next(p['manifest_path'] for p in data['packages'] if p['name']=='gpui-mobile')")")"
# Compile the IME bridge from the exact revision linked into the native library.
java="$platform/src/android/java/dev/gpui/mobile"
work="$target/android"
mkdir -p "$work"
stage="$(mktemp -d "$work/package.XXXXXX")"
trap 'python3 -c "import shutil,sys;shutil.rmtree(sys.argv[1])" "$stage"' EXIT
mkdir -p "$stage"/{classes,res/drawable-nodpi,res/values,assets/fonts} "$stage/lib/$abi"
cp crates/outpost-native-ui/assets/attention-bell.wav "$stage/assets/"
# The renderer needs CBDT glyphs on devices with COLRv1 system emoji.
cp "$platform/example/android/gradle/app/src/main/assets/fonts/NotoColorEmoji.ttf" "$stage/assets/fonts/"
cp "$src/NotoColorEmoji-OFL.txt" "$stage/assets/fonts/"
cp public/outpost-256.png "$stage/res/drawable-nodpi/outpost.png"
cp "$src"/res/values/*.xml "$stage/res/values/"
# Keep symbols in the Cargo artifact for native crash reports.
"$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin/llvm-strip --strip-unneeded \
    -o "$stage/lib/$abi/liboutpost_android.so" "$target/aarch64-linux-android/debug/liboutpost_android.so"
cd "$stage"
javac --release 17 -classpath "$android" -d classes "$java/GpuiInputActivity.java" "$java/GpuiPlatformView.java" \
    "$platform/src/packages/clipboard/java/dev/gpui/mobile/GpuiClipboard.java" "$src"/*.java
d8 --min-api "$min_sdk" --lib "$android" --output . classes/dev/gpui/mobile/*.class
aapt2 compile --dir res -o resources.zip
aapt2 link -A assets -I "$android" -o raw.apk --manifest "$src/AndroidManifest.xml" \
    --min-sdk-version "$min_sdk" --target-sdk-version 35 --version-code 1 --version-name "$version" resources.zip
zip -q -0 raw.apk classes.dex lib/"$abi"/*.so
zipalign -P 16 -f 4 raw.apk aligned.apk
key="$work/debug.keystore"
if [[ ! -f "$key" ]]; then
    keytool -genkeypair -keystore "$key" -alias androiddebugkey -storepass android -keypass android \
        -keyalg RSA -keysize 2048 -validity 3650 -dname "CN=Outpost Local Debug"
fi
apk="$work/Outpost.apk"
apksigner sign --ks "$key" --ks-pass pass:android --out "$apk" aligned.apk
apksigner verify "$apk"
echo "Built ARM64 debug APK at $apk"
if [[ "$mode" == run ]]; then
    adb shell am force-stop dev.outpost.android
    adb install --no-incremental -r "$apk"
    adb shell am start -W -n dev.outpost.android/dev.gpui.mobile.GpuiActivity
fi

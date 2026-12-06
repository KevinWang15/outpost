#!/bin/sh
# Starts the bundled server on macOS and Linux.
set -eu
umask 077
resources=$1
revision=$(cat "$resources/runtime.sha256")
case "$revision" in ''|*[!0-9a-f]*) exit 1 ;; esac
[ "${#revision}" -eq 64 ]
cache="$HOME/.outpost/all-in-one"
runtime="$cache/$revision"
mkdir -p "$cache"
if [ "${2:-}" != locked ]; then
  if [ "$(uname -s)" = Darwin ]; then
    exec /usr/bin/lockf -ks -t 0 "$cache/server.lock" /bin/sh "$0" "$resources" locked
  fi
  exec flock -n -E 75 "$cache/server.lock" /bin/sh "$0" "$resources" locked
fi
if [ ! -x "$runtime/node" ]; then
  stage=$(mktemp -d "$cache/unpack.XXXXXXXX")
  trap 'rm -rf "$stage"' EXIT
  archive="$resources/runtime.tar.gz"
  if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum < "$archive")
  else
    actual=$(shasum -a 256 < "$archive")
  fi
  [ "${actual%% *}" = "$revision" ] || { echo 'Bundled runtime checksum mismatch' >&2; exit 1; }
  tar -xzf "$archive" -C "$stage"
  [ -x "$stage/node" ] && [ -f "$stage/dist/server/server.js" ]
  mv "$stage" "$runtime"
  trap - EXIT
fi
cd "$runtime"
export NODE_ENV=production OUTPOST_MODE=local PORT=6620
export OUTPOST_DATA_DIR="$HOME/.outpost" OUTPOST_TERMINAL_ASSET_DIR="$runtime/machine"
unset OUTPOST_MACHINE_ORIGIN OUTPOST_TRUST_PROXY HOST NODE_OPTIONS NODE_PATH
if [ -x "$resources/../linux-desktop/bin/Xvfb" ]; then
  export OUTPOST_LOCAL_HELPER_BIN="$resources/../linux-desktop/bin"
fi
exec /bin/sh "$runtime/supervise.sh"

#!/bin/sh
# The OS lock covers this supervisor and its child. The server owns the final
# bind to port 6620 when another process starts between detection and launch.
set -u
if ! ./node --version >/dev/null; then
  echo 'The bundled Node.js runtime could not execute.' >&2
  exit 1
fi
while :; do
  started=$(date +%s)
  ./node dist/server/server.js >/dev/null && exit 0
  # Surface setup errors immediately. Restart a server that failed after startup.
  [ $(( $(date +%s) - started )) -ge 10 ] || exit 1
  sleep 3
done

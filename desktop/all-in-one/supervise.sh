#!/bin/sh
# The OS file lock covers this supervisor and its child. Each launch reuses an
# occupied port. After a crash, allow another server to take over before retrying.
set -u
while ./node -e 'const s=require("node:net").connect(6620,"127.0.0.1");s.once("connect",()=>{s.end();process.exitCode=1});s.once("error",e=>{process.exitCode=e.code==="ECONNREFUSED"?0:1})'; do
  started=$(date +%s)
  ./node dist/server/server.js >/dev/null && exit 0
  # Surface configuration and WSL setup failures to Desktop on first launch.
  [ $(( $(date +%s) - started )) -ge 10 ] || exit 1
  sleep 3
done

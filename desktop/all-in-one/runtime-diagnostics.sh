#!/bin/sh
# This runs only in the disposable WSL release-test distribution after a failure.
set -x
uname -a
ls -la "$HOME/.outpost/all-in-one"
for runtime in "$HOME/.outpost/all-in-one"/*; do
  [ -x "$runtime/node" ] || continue
  cd "$runtime" || exit 1
  ls -lh ./node
  od -An -tx1 -N64 ./node
  ldd ./node
  /lib64/ld-linux-x86-64.so.2 ./node --version
  ./node --version
  ./node -e 'console.log(process.platform,process.arch,process.versions.node)'
  ./node -e 'const s=require("node:net").connect(6620,"127.0.0.1");s.on("connect",()=>s.end());s.on("error",e=>console.error(e))'
  timeout 12 /bin/sh -x ./supervise.sh
  OUTPOST_MODE=local PORT=6620 HOST=127.0.0.1 timeout 12 ./node ./dist/server/server.js
done
exit 0

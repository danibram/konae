#!/bin/bash
# usage: start_kernel.sh <wasm|deno> <port> <app folder> <app id> <timing dir>
set -euo pipefail
kind=$1 port=$2 root=$3 app=$4 timing=$5
bin=/private/tmp/konae-fn-measure-bin
data=$root/.konae/kernel
mkdir -p "$data/apps" "$timing" /private/tmp/konae-fn-measure-run/wasm-cache
chmod 700 /private/tmp/konae-fn-measure-run/wasm-cache
[ -L "$data/apps/$app" ] || ln -s "$root" "$data/apps/$app"
if [ "$kind" = wasm ]; then
  runner=$bin/konae-functions-runner-wasm
else
  runner=$bin/konae-functions-runner
fi
env -i PATH="$PATH" HOME="$HOME" \
  KONAE_FUNCTIONS_RUNNER="$runner" KONAE_FUNCTIONS_RUNNER_KIND="$kind" KONAE_FUNCTIONS_DEVELOPMENT=1 \
  KONAE_FUNCTIONS_PREPARER=$bin/konae-functions-prepare \
  KONAE_FUNCTIONS_WASM_CACHE=/private/tmp/konae-fn-measure-run/wasm-cache \
  KONAE_BIND=127.0.0.1 KONAE_DATA_DIR="$data" KONAE_KERNEL_PORT="$port" \
  KONAE_PUBLIC_ORIGIN="http://localhost:$port" KONAE_HOST_SUFFIX=localhost \
  KONAE_EXECUTION_MODE=test KONAE_MAIL_TRANSPORT=development \
  KONAE_FILES_QUOTA_BYTES=1099511627776 \
  KONAE_TIMING_DIR="$timing" \
  "$bin/kernel" > "$timing/kernel.out" 2>&1 &
echo $! > "$timing/kernel.pid"
echo "kernel pid $(cat "$timing/kernel.pid")"

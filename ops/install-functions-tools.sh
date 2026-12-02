#!/bin/sh
set -eu

directory=/usr/local/lib/konae
wasm=${1:?missing Wasm runner SHA-256}
deno=${2:?missing Deno runner SHA-256}
preparer=${3:?missing Functions preparer SHA-256}

printf '%s  %s\n' \
  "$wasm" "$directory/functions-runner-wasm-$wasm" \
  "$deno" "$directory/functions-runner-deno-$deno" \
  "$preparer" "$directory/functions-prepare-$preparer" \
  | sha256sum --check --strict --status
mv "$directory/functions-runner-wasm-$wasm" "$directory/functions-runner-wasm"
mv "$directory/functions-runner-deno-$deno" "$directory/functions-runner-deno"
mv "$directory/functions-prepare-$preparer" "$directory/functions-prepare"

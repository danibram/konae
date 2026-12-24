#!/bin/sh
set -eu

directory=/usr/local/lib/konae
wasm=${1:?missing Wasm runner SHA-256}
preparer=${2:?missing Functions preparer SHA-256}

printf '%s  %s\n' \
  "$wasm" "$directory/functions-runner-wasm-$wasm" \
  "$preparer" "$directory/functions-prepare-$preparer" \
  | sha256sum --check --strict --status
mv "$directory/functions-runner-wasm-$wasm" "$directory/functions-runner-wasm"
mv "$directory/functions-prepare-$preparer" "$directory/functions-prepare"

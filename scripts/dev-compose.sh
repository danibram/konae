#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
case "$(uname -m)" in
  arm64|aarch64) arch=arm64 ;;
  x86_64|amd64) arch=amd64 ;;
  *) echo "arquitectura del host no admitida: $(uname -m)" >&2; exit 2 ;;
esac
output=${KONAE_FUNCTIONS_RUNNER_CONTEXT:-$root/.konae/functions-runner}
expected=''
case "$arch" in
  amd64) expected='x86-64' ;;
  arm64) expected='ARM aarch64' ;;
esac
runner="$output/konae-functions-runner-wasm"
deno_runner="$output/konae-functions-runner-deno"
preparer="$output/konae-functions-prepare"
valid=0
if [ -x "$runner" ] && [ -x "$deno_runner" ] && [ -x "$preparer" ] && command -v file >/dev/null 2>&1; then
  description=$(file -b "$runner")
  wasmtime=$(sed -n 's/^wasmtime = .*"=\([0-9.]*\)".*/\1/p' "$root/kernel-rs/functions-runner-wasm/Cargo.toml")
  case "$description" in
    *"$expected"*) if LC_ALL=C grep -aqF "$wasmtime" "$runner"; then valid=1; fi ;;
  esac
fi
if [ "$valid" -ne 1 ]; then
  sh "$root/scripts/build-functions-runner.sh" "$arch" "$output"
fi
KONAE_FUNCTIONS_RUNNER_SHA256=$(shasum -a 256 "$runner" | awk '{print $1}')
KONAE_FUNCTIONS_DENO_RUNNER_SHA256=$(shasum -a 256 "$deno_runner" | awk '{print $1}')
KONAE_FUNCTIONS_PREPARER_SHA256=$(shasum -a 256 "$preparer" | awk '{print $1}')
export KONAE_FUNCTIONS_RUNNER_SHA256 KONAE_FUNCTIONS_DENO_RUNNER_SHA256 KONAE_FUNCTIONS_PREPARER_SHA256
cd "$root"
KONAE_FUNCTIONS_RUNNER_CONTEXT="$output" docker compose "$@"

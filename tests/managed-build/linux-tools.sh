#!/bin/sh
set -eu

if [ "$#" != 2 ]; then
  echo "Usage: $0 OUTPUT_DIR kernel|konae|both|wasm" >&2
  exit 2
fi
binary=$2
case "$binary" in kernel|konae|both|wasm) ;; *) exit 2 ;; esac
. "$(dirname "$0")/linux-env.sh"
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
mkdir -p "$1"
out=$(cd "$1" && pwd)

if [ "$binary" != wasm ]; then
  container_run --rm \
    -v "$repo/kernel-rs:/repo/kernel-rs:ro" -w /repo/kernel-rs -v "$out:/export" \
    -v konae-ci47-registry:/usr/local/cargo/registry -v konae-ci47-target:/repo/kernel-rs/target \
    -e CARGO_INCREMENTAL=0 "$builder" sh -ec '
      if [ "$1" = both ]; then
        cargo build --locked -j 3
        set -- kernel konae
      else
        cargo build --locked -j 3 -p "$1" --bin "$1"
      fi
      for item do
        temp=$(mktemp "/export/.$item.XXXXXX")
        install -m 755 "target/debug/$item" "$temp"
        mv "$temp" "/export/$item"
      done
    ' sh "$binary"
fi
actual=$("$engine" image inspect --format '{{index .Config.Labels "org.opencontainers.image.version"}}' "$runtime" 2>/dev/null || true)
if [ "$actual" != "$version" ]; then
  "$engine" pull --platform linux/arm64 "$runtime"
  actual=$("$engine" image inspect --format '{{index .Config.Labels "org.opencontainers.image.version"}}' "$runtime")
  [ "$actual" = "$version" ] || { echo "Expected Konae $version, found $actual." >&2; exit 1; }
fi
echo "Using $runtime for the Wasm tools"
container_run --rm -v "$out:/export" --entrypoint sh "$runtime" -ec '
  cd /usr/local/lib/konae
  sha256sum functions-runner-wasm functions-prepare > /tmp/tools.sha256
  for tool in functions-runner-wasm functions-prepare; do
    temp=$(mktemp "/export/.$tool.XXXXXX")
    install -m 755 "$tool" "$temp"
    mv "$temp" "/export/$tool"
  done
  cd /export
  sha256sum -c /tmp/tools.sha256
  if [ "$1" = both ]; then set -- kernel konae; fi
  if [ "$1" = wasm ]; then set --; fi
  sha256sum "$@" functions-runner-wasm functions-prepare
' sh "$binary"

#!/bin/sh
set -eu

if [ "$#" != 2 ]; then
  echo "Usage: $0 OUTPUT_DIR kernel|konae" >&2
  exit 2
fi
binary=$2
case "$binary" in kernel|konae) ;; *) exit 2 ;; esac
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
mkdir -p "$1"
out=$(cd "$1" && pwd)
builder=rust@sha256:c1e5f19e773b7878c3f7a805dd00a495e747acbdc76fb2337a4ebf0418896b33
runtime=ghcr.io/danibram/konae@sha256:4c0eb2fdfb1a6b84806a440072991f8f1faf28670f229f35bb16ed6353bcec50

docker run --rm --platform linux/arm64 \
  -v "$repo/kernel-rs:/src:ro" -w /src -v "$out:/export" \
  -v konae-ci47-registry:/usr/local/cargo/registry -v konae-ci47-target:/target \
  -e CARGO_TARGET_DIR=/target -e CARGO_INCREMENTAL=0 "$builder" sh -ec '
    cargo build --locked -j 4 -p "$1" --bin "$1"
    temp=$(mktemp "/export/.$1.XXXXXX")
    install -m 755 "/target/debug/$1" "$temp"
    mv "$temp" "/export/$1"
  ' sh "$binary"
docker run --rm --platform linux/arm64 -v "$out:/export" --entrypoint sh "$runtime" -ec '
  cd /usr/local/lib/konae
  printf "%s\n" \
    "aa0343b76e3c51cabbf6aa020d4ca113167bf067d207f00f0a12e4f7d4541e52  functions-runner-wasm" \
    "75199111227ddea74b8914fa5576a39966d48659205c5fab16b31d5557e0bda3  functions-prepare" | sha256sum -c -
  for tool in functions-runner-wasm functions-prepare; do
    temp=$(mktemp "/export/.$tool.XXXXXX")
    install -m 755 "$tool" "$temp"
    mv "$temp" "/export/$tool"
  done
  cd /export
  sha256sum "$1" functions-runner-wasm functions-prepare
' sh "$binary"

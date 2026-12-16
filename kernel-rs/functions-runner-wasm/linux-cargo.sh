#!/bin/sh
# Wasmtime 48 accepts an open file for Module but only a path for Component.
# Keep the patch local to this build until both types accept a File.
set -eu
cd "$(dirname "$0")"
version=48.0.11
checksum=3059629769d95e301589c3211149aa64f76e5792556e0b6dad5d45c9c62cb1d8
host=$(rustc -vV | sed -n 's/^host: //p')
case "$host" in
  *-linux-*) ;;
  *) echo "Use cargo directly outside Linux" >&2; exit 1 ;;
esac
cargo fetch --locked --target "$host"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
archive=$(find "${CARGO_HOME:-$HOME/.cargo}/registry/cache" -name "wasmtime-$version.crate" -print -quit)
printf '%s  %s\n' "$checksum" "$archive" | sha256sum --check --status
tar -xzf "$archive" -C "$work" --strip-components=1
patch -s -d "$work" -p1 --fuzz=0 < wasmtime-open-file.patch
KONAE_WASMTIME_OPEN_FILE=1 cargo --config "paths=['$work']" "$@"

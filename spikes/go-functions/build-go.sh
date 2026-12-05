#!/bin/sh
set -eu
spike=$(CDPATH='' cd -- "$(dirname "$0")" && pwd)
wit="$spike/../../kernel-rs/functions-runner-wasm/guest/starling.wit"
: "${KONAE_GO:=/tmp/konae-go/go/bin/go}"
: "${KONAE_COMPONENTIZE_GO:=/tmp/konae-functions-go-adapter-spike-bin/componentize-go}"
: "${KONAE_STARLING_TOOLS:=/tmp/konae-starling-tools}"
: "${KONAE_JCO:=$KONAE_STARLING_TOOLS/node_modules/.bin/jco}"
: "${KONAE_NODE:=/opt/homebrew/bin/node}"
export PATH="$(dirname "$KONAE_GO"):$(dirname "$KONAE_NODE"):${PATH:-/usr/bin:/bin}"
export GOTOOLCHAIN=local
[ "$("$KONAE_COMPONENTIZE_GO" --version)" = 'componentize-go 0.5.4' ]
[ "$("$KONAE_JCO" --version)" = '1.42.0' ]
case "$("$KONAE_GO" version)" in
  'go version go1.27.4 '*) ;;
  *) exit 1 ;;
esac

output=$1
case "$output" in
  /*) ;;
  *) output="$PWD/$output" ;;
esac
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
sed '/^world ipc/,$d' "$wit" > "$stage/preview1.wit"
printf '\nworld reactor { import host; }\n' >> "$stage/preview1.wit"
"$KONAE_JCO" parse "$spike/preview1.wat" -o "$stage/preview1.wasm"
"$KONAE_JCO" embed "$stage/preview1.wasm" --wit "$stage/preview1.wit" -o "$stage/preview1-typed.wasm"

cp -R "$spike/guest/." "$stage/"
cd "$stage"
"$KONAE_COMPONENTIZE_GO" -d "$wit" -w ipc --ignore-toml-files bindings --format >&2
GOFLAGS="${GOFLAGS:+$GOFLAGS }-mod=readonly -trimpath" \
  "$KONAE_COMPONENTIZE_GO" -d "$wit" -w ipc --ignore-toml-files build \
  --go "$KONAE_GO" --adapt "$stage/preview1-typed.wasm" -o "$output"

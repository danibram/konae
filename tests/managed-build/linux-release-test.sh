#!/bin/sh
set -eu

if [ "$#" -lt 1 ]; then
  echo "Usage: $0 LINUX_TOOLS [--no-worker] [BUN_TEST_ARGS...]" >&2
  exit 2
fi
tools=$(cd "$1" && pwd)
shift
worker=yes
if [ "${1:-}" = --no-worker ]; then
  worker=no
  shift
fi
. "$(dirname "$0")/linux-env.sh"
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
for tool in functions-prepare functions-runner-wasm; do test -x "$tools/$tool"; done
node_volume=konae-ci47-node-${KONAE_TEST_RUN:-manual}
bun_volume=konae-ci47-bun-${KONAE_TEST_RUN:-manual}
container_run --rm -v "$bun_volume:/tools" -v "$repo:/repo:ro" -v "$tools:/export" \
  -v "$node_volume:/stage/node_modules" -w /stage --entrypoint sh "$bun" -ec '
  install -m 755 "$(command -v bun)" /tools/bun
  cp /repo/package.json /repo/bun.lock .
  bun install --frozen-lockfile
  if [ "$1" = no ]; then exit 0; fi
  cp -R /repo/scripts .
  cp -R /repo/src .
  ln -s /repo/kernel-rs kernel-rs
  KONAE_BINARY_OUTFILE=/export/build-cli bun scripts/build-konae-binary.ts
' sh "$worker"
mkdir -p "$tools/reports"
container_run --rm -v "$repo:/repo:ro" -w /repo -v "$tools/reports:/reports" \
  -v "$node_volume:/repo/node_modules:ro" -v "$tools:/usr/local/lib/konae:ro" -v "$bun_volume:/tools:ro" \
  -v konae-ci47-target:/repo/kernel-rs/target -v konae-ci47-registry:/usr/local/cargo/registry \
  -e CARGO_INCREMENTAL=0 -e CARGO_BUILD_JOBS=3 -e KONAE_FUNCTIONS_RUNNER_KIND=wasm \
  "$builder" sh -ec '
    cargo fetch --locked --target aarch64-unknown-linux-gnu --manifest-path kernel-rs/Cargo.toml
    cargo test --locked --offline --manifest-path kernel-rs/Cargo.toml -p konae --bin konae --no-run
    exec /tools/bun test tests/managed-release.integration.test.ts "$@"
  ' sh "$@"

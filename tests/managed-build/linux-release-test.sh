#!/bin/sh
set -eu

if [ "$#" -lt 1 ]; then
  echo "Usage: $0 LINUX_TOOLS [BUN_TEST_ARGS...]" >&2
  exit 2
fi
tools=$(cd "$1" && pwd)
shift
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
builder=rust@sha256:c1e5f19e773b7878c3f7a805dd00a495e747acbdc76fb2337a4ebf0418896b33
bun=oven/bun@sha256:06bd53b80989da758c8d2995ba711733090caf688bab09e7d4b21c6c8df728b7
for tool in functions-prepare functions-runner-wasm; do test -x "$tools/$tool"; done
docker run --rm --platform linux/arm64 -v konae-ci47-bun:/tools \
  -v "$repo/package.json:/stage/package.json:ro" -v "$repo/bun.lock:/stage/bun.lock:ro" \
  -v konae-ci47-node:/stage/node_modules -w /stage --entrypoint sh "$bun" -ec '
  install -m 755 "$(command -v bun)" /tools/bun
  bun install --frozen-lockfile
'
docker run --rm --platform linux/arm64 -v "$repo:/repo:ro" -w /repo \
  -v konae-ci47-node:/repo/node_modules:ro -v "$tools:/usr/local/lib/konae:ro" -v konae-ci47-bun:/tools:ro \
  -v konae-ci47-target:/repo/kernel-rs/target -v konae-ci47-registry:/usr/local/cargo/registry \
  -e CARGO_INCREMENTAL=0 -e CARGO_BUILD_JOBS=4 -e KONAE_FUNCTIONS_RUNNER_KIND=wasm \
  "$builder" sh -ec '
    cargo fetch --locked --target aarch64-unknown-linux-gnu --manifest-path kernel-rs/Cargo.toml
    exec /tools/bun test tests/managed-release.integration.test.ts "$@"
  ' sh "$@"

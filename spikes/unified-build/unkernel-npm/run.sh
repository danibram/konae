#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
dir=$(cd "${1:?Pass the directory created by prepare.sh}" && pwd)
out=$(mktemp -d "$dir/out/run.XXXXXX")
profile=fixture
if [ -f "$dir/project-tree" ]; then profile=project; fi
image=node@sha256:3529ef69feecddd94e9c5ecd3d25a96f2f23ea40661f494f932ae2b12ab1977c
node "$here/node.mjs" "$dir" "$out/mac.json" "$profile"
docker run --rm --platform linux/arm64 --network none \
  -v "$here:/runner:ro" -v "$dir:/input:ro" -v "$out:/out" "$image" \
  node /runner/node.mjs /input /out/linux.json "$profile"
bun "$here/browser.mjs" "$dir" "$out/chrome.json" "$profile"
bun "$here/verify.mjs" "$dir" "$out" "$profile"
if [ "$profile" = fixture ]; then
  bun "$here/verify-kernel.mjs" "$out"
fi
echo "Verified results in $out/results.json"

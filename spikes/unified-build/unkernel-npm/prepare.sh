#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
dir=${1:?Pass an empty directory for the inputs and results}
mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
if [ -n "$(ls -A "$dir")" ]; then
  echo "Choose an empty directory for this experiment." >&2
  exit 1
fi
image=node@sha256:3529ef69feecddd94e9c5ecd3d25a96f2f23ea40661f494f932ae2b12ab1977c
version=0.3.0-261130-3ef745b
mkdir "$dir/fixture" "$dir/out"
if [ "$#" -eq 2 ]; then
  project=$(cd "$2" && pwd)
  tree=$(git -C "$project" rev-parse "HEAD:$(git -C "$project" rev-parse --show-prefix)")
  root=$(git -C "$project" rev-parse --show-toplevel)
  git -C "$root" archive --format=tar.gz --output="$dir/sources.tgz" "$tree"
  tar -xzf "$dir/sources.tgz" -C "$dir/fixture"
  if [ ! -f "$dir/fixture/package-lock.json" ]; then
    echo "The committed app needs a package-lock.json for npm ci." >&2
    exit 1
  fi
  printf '%s\n' "$tree" > "$dir/project-tree"
else
  cp -R "$here/fixture/." "$dir/fixture/"
  COPYFILE_DISABLE=1 tar -czf "$dir/sources.tgz" -C "$dir/fixture" .
fi
for name in dist server node_modules; do
  if [ -e "$dir/fixture/$name" ] || [ -L "$dir/fixture/$name" ]; then
    echo "The PoC needs clean output paths and a fresh install. Found $name in the source snapshot." >&2
    exit 1
  fi
done
npm install --prefix "$dir/tools" --ignore-scripts --no-audit --no-fund "unkernel@$version"
(cd "$dir/tools" && node --input-type=module -e '
  import { fetchDistro } from "unkernel/node";
  import { copyFile } from "node:fs/promises";
  await copyFile(await fetchDistro("debian"), "../debian.erofs");
')
cp -R "$dir/tools/node_modules/unkernel/dist" "$dir/sdk"
docker run --rm --platform linux/arm64 "$image" tar czf - -C /usr/local bin/node lib/node_modules/npm > "$dir/node-tools.tgz"
docker run --rm --platform linux/arm64 -v "$dir:/p" -w /p/fixture "$image" \
  npm ci --ignore-scripts --cache /p/cache --no-audit --no-fund
mkdir -p "$dir/cache/_cacache"
tar -czf "$dir/npm-cache.tgz" -C "$dir/cache" _cacache

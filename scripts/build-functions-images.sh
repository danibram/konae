#!/bin/sh
set -eu

bundle=${1:?usage: build-functions-images.sh <runner-bundle-dir> <tag-prefix>}
prefix=${2:?usage: build-functions-images.sh <runner-bundle-dir> <tag-prefix>}
runner="$bundle/konae-functions-runner-wasm"
preparer="$bundle/konae-functions-prepare"
test -x "$runner" && test -x "$preparer" || { echo "The runner or preparation helper is not executable in $bundle" >&2; exit 1; }
command -v docker >/dev/null 2>&1 || { echo "docker no está instalado" >&2; exit 1; }
command -v file >/dev/null 2>&1 || { echo "file no está instalado" >&2; exit 1; }

description=$(file -b "$runner")
case "$description" in
  *"ARM aarch64"*) platform=linux/arm64 ;;
  *"x86-64"*) platform=linux/amd64 ;;
  *) echo "arquitectura del runner no reconocida: $description" >&2; exit 1 ;;
esac
runner_sha256=$(shasum -a 256 "$runner" | awk '{print $1}')
preparer_sha256=$(shasum -a 256 "$preparer" | awk '{print $1}')

case "${3:-both}" in
  kernel|konae) images=$3 ;;
  both) images="kernel konae" ;;
  *) exit 2 ;;
esac
for image in $images; do
  set --
  if [ -n "${KONAE_IMAGE_CACHE:-}" ]; then
    set -- --cache-from "type=gha,scope=$KONAE_IMAGE_CACHE"
  fi
  docker buildx build "$@" --load --platform "$platform" --build-context "functions-runner=$bundle" \
    --build-arg "FUNCTIONS_RUNNER_SHA256=$runner_sha256" \
    --build-arg "FUNCTIONS_PREPARER_SHA256=$preparer_sha256" \
    -f "Dockerfile.$image" -t "$prefix-$image" .
done

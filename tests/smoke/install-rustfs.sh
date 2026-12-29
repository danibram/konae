#!/usr/bin/env bash
set -euo pipefail
work=$1
mkdir -p "$work"
server=1.0.4
client=RELEASE.2025-08-13T08-35-41Z
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    arch=amd64
    platform=linux-x86_64-musl
    rustfs_sha=4924ad4b699b9f59943051efedae2d1eb6d4cac503a1b0384c4b25f7c2c31b5c
    mc_sha=01f866e9c5f9b87c2b09116fa5d7c06695b106242d829a8bb32990c00312e891 ;;
  Linux-aarch64)
    arch=arm64
    platform=linux-aarch64-musl
    rustfs_sha=81414fd0e41969f4f5c2e0555951cee76d3f224c112c269c80f52b31276f187a
    mc_sha=14c8c9616cfce4636add161304353244e8de383b2e2752c0e9dad01d4c27c12c ;;
  Darwin-arm64)
    arch=arm64
    platform=macos-aarch64
    rustfs_sha=49057482769d7904ef95dc40457d71122f48cbb8e9e0725a0817a3ec6daf8270
    mc_sha=a877fd0c183409da9f20f9d6e1811987298bbbca1aa03428eebdffba79fb9445 ;;
  *) echo "Unsupported RustFS platform: $(uname -sm)" >&2; exit 2 ;;
esac
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
os=$(uname -s | tr '[:upper:]' '[:lower:]')
curl -fsSL --retry 3 "https://github.com/rustfs/rustfs/releases/download/$server/rustfs-$platform-v$server.zip" -o "$tmp/rustfs.zip"
curl -fsSL --retry 3 "https://github.com/minio/mc/releases/download/$client/mc.$os-$arch.$client" -o "$tmp/mc"
(
  cd "$tmp"
  printf '%s  %s\n' "$rustfs_sha" rustfs.zip "$mc_sha" mc | shasum -a 256 -c -
  unzip -q rustfs.zip rustfs
)
install -m 755 "$tmp/rustfs" "$tmp/mc" "$work/"
printf '%s\n' "$arch"

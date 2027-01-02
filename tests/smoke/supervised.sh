#!/usr/bin/env bash
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
binary=$(realpath "$1")
root=$(mktemp -d)
mkdir -p "$root"/{data,editor,tmp,etc}
install -m 755 "$binary" "$root/konae"
ldd "$binary" | awk '/=> \// { print $3 } $1 ~ /^\// { print $1 }' |
  while read -r library; do cp -L --parents "$library" "$root"; done
tar -C "$root" -cf - . | sudo podman import - localhost/konae-drill:local
sudo env GITHUB_ACTIONS=true PATH="$PATH" PYTHONDONTWRITEBYTECODE=1 \
  python3 tests/smoke/with-rustfs.py python3 tests/smoke/traffic-restart.py \
  "$binary" --supervised --cycles 100 --report supervised.json

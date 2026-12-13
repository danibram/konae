#!/usr/bin/env bash
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
if [[ $# == 4 ]]; then
  export PREVIOUS_IMAGE="$1" CANDIDATE_IMAGE="$2"
  report="$work/upgrade.json"
elif [[ $# == 1 ]]; then
  report="$1"
else
  exit 2
fi
server=RELEASE.2025-09-07T16-13-09Z
client=RELEASE.2025-08-13T08-35-41Z
case "$(uname -m)" in
  x86_64)
    arch=amd64
    minio_sha=7c5bd8512c6e966455b1d198209358b2d191c77a83ab377c4073281065fb855f
    mc_sha=01f866e9c5f9b87c2b09116fa5d7c06695b106242d829a8bb32990c00312e891 ;;
  aarch64)
    arch=arm64
    minio_sha=5c83cd2cf151717ba0243f73e1c7802ff36e272b67144bdd7f1f7d684fd6f03d
    mc_sha=14c8c9616cfce4636add161304353244e8de383b2e2752c0e9dad01d4c27c12c ;;
  *) exit 2 ;;
esac
curl -fsSL --retry 3 "https://github.com/minio/minio/releases/download/$server/minio.linux-$arch.$server" -o "$work/minio"
curl -fsSL --retry 3 "https://github.com/minio/mc/releases/download/$client/mc.linux-$arch.$client" -o "$work/mc"
printf '%s  %s\n' "$minio_sha" "$work/minio" "$mc_sha" "$work/mc" | sha256sum -c -
for role in previous candidate; do
  install -m 755 tests/smoke/upgrade-image.sh "$work/$role"
done
chmod +x "$work/minio" "$work/mc"
export PATH="$work:$PATH"
docker pull "$PREVIOUS_IMAGE"
docker pull "$CANDIDATE_IMAGE"
python3 tests/smoke/with-minio.py python3 tests/smoke/upgrade.py \
  "$work/previous" "$work/candidate" --image --report "$report"
if [[ $# == 4 ]]; then
  [[ "$arch" == "$3" ]]
  python3 tests/smoke/qualify-images.py "$report" "$arch" "$4"
fi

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
arch=$(bash tests/smoke/install-rustfs.sh "$work" | tail -1)
for role in previous candidate; do
  install -m 755 tests/smoke/upgrade-image.sh "$work/$role"
done
export PATH="$work:$PATH"
docker pull "$PREVIOUS_IMAGE"
if [[ $# == 1 && -z "${KONAE_RELEASE_EVIDENCE:-}" && "$CANDIDATE_IMAGE" =~ ^sha256:[a-f0-9]{64}$ ]]; then
  docker image inspect "$CANDIDATE_IMAGE" --format '{{.Id}}'
else
  docker pull "$CANDIDATE_IMAGE"
fi
python3 tests/smoke/with-rustfs.py python3 tests/smoke/upgrade.py \
  "$work/previous" "$work/candidate" --image --report "$report"
if [[ $# == 4 ]]; then
  [[ "$arch" == "$3" ]]
  python3 tests/smoke/qualify-images.py "$report" "$arch" "$4"
elif [[ -n "${KONAE_RELEASE_EVIDENCE:-}" ]]; then
  docker pull "$LATENCY_REFERENCE_IMAGE"
  python3 tests/smoke/qualify-images.py "$report" "$arch" "$KONAE_RELEASE_EVIDENCE" --release --reference "$LATENCY_REFERENCE_IMAGE"
fi

#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../../../.."
probe=spikes/functions-performance/concurrency
out=${1:-$(mktemp -d)}
mkdir -p "$out"
out=$(cd "$out" && pwd)
if [[ -n "$(ls -A "$out")" ]]; then
  echo "Use an empty results directory." >&2
  exit 1
fi
if [[ $# -gt 0 ]]; then shift; fi
tmp=$(mktemp -d)
container=
cleanup() {
  if [[ -n "$container" ]]; then docker rm -f "$container" >/dev/null; fi
  rm -rf "$tmp"
}
trap cleanup EXIT
mkdir "$tmp/fixture"
git archive a72833edb0f769dd1946e7cf0af97038896f532d:spikes/functions-next \
  run.py records.mjs workload.json schema.sql next | tar -xf - -C "$tmp/fixture"
python3 - "$tmp/fixture" <<'PY'
from pathlib import Path
import sys
fixture=Path(sys.argv[1])
for file in ("run.py","next/package.json","next/package-lock.json"):
    path=fixture/file
    text=path.read_text().replace("4.13.13","4.13.19")
    if file.endswith("lock.json"):
        import json
        old=json.loads(text)["packages"]["node_modules/hono"]["integrity"]
        text=text.replace(old,"sha512-KmXvQAXwcAHV+muzbIwoJ23niEB5nMoDVr9WcRkU8mvjUECm/1+7v4Jgp7P7a+H6MLFrh+vXrGonGrGS+RQfkA==")
    path.write_text(text)
PY
target=k6-benchmark
if [[ "${1:-}" == --sharing ]]; then target=k6-sharing; fi
if [[ "${1:-}" == --worker-phases ]]; then target=k6-trace; fi
if [[ "${1:-}" == --entry-phases ]]; then target=k6-entry; fi
if [[ "${1:-}" == --reply-phases ]]; then target=k6-reply; fi
options=(--network none)
if [[ "${BENCH_USAGE_BARRIER:-}" == 1 ]]; then options+=(-e BENCH_USAGE_BARRIER=1); fi
if [[ -n "${BENCH_MIMALLOC:-}" ]]; then
  if [[ ( "${1:-}" != --worker-counts && "${1:-}" != --target-rps ) || "$BENCH_MIMALLOC" != /* || ! -f "$BENCH_MIMALLOC" ]]; then
    echo "Use --worker-counts or --target-rps and set BENCH_MIMALLOC to the absolute path of a Linux mimalloc library." >&2
    exit 1
  fi
  options+=(-v "$BENCH_MIMALLOC:/probe/libmimalloc.so.2:ro" -e BENCH_MIMALLOC=1)
fi
if [[ -n "${BENCH_BINARIES:-}" ]];then
  target=k6-client
  options+=(-v "$(cd "$BENCH_BINARIES" && pwd):/bench:ro")
fi
docker buildx build --load --iidfile "$tmp/image" --build-context "fixture=$tmp/fixture" \
  --build-arg HONO_VERSION=4.13.19 --target "$target" -f "$probe/Dockerfile" .
container=$(docker create "${options[@]}" "$(cat "$tmp/image")" "$@")
echo "Results go to $out"
docker start -a "$container" >"$out/log.txt" 2>&1 || status=$?
docker cp "$container:/results/." "$out/"
if [[ -n "${status:-}" ]]; then tail -30 "$out/log.txt" >&2; exit "$status"; fi
python3 "$probe/k6/summarize.py" "$out"

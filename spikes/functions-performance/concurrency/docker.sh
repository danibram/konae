#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../../.."
probe=spikes/functions-performance/concurrency
out=${1:-$(mktemp -d)}
mkdir -p "$out"
out=$(cd "$out" && pwd)
tmp=$(mktemp -d)
container=
cleanup() {
  if [[ -n "$container" ]]; then docker rm -f "$container" >/dev/null; fi
  rm -rf "$tmp"
}
trap cleanup EXIT
mkdir "$tmp/fixture"
git archive a72833edb0f769dd1946e7cf0af97038896f532d:spikes/functions-next \
  run.py records.mjs workload.json schema.sql | tar -xf - -C "$tmp/fixture"
cp "$probe/Dockerfile" "$tmp/Dockerfile"
build=(--target benchmark)
if [[ -n "${BENCH_BINARIES:-}" ]]; then
  printf '\nFROM client AS packaged\nCOPY --from=artifacts / /bench/\n' >> "$tmp/Dockerfile"
  build=(--target packaged --build-context "artifacts=$BENCH_BINARIES")
fi
docker buildx build --load --iidfile "$tmp/image" --build-context "fixture=$tmp/fixture" \
  "${build[@]}" -f "$tmp/Dockerfile" .
image=$(cat "$tmp/image")
run_profile() {
  local name=$1
  shift
  echo "Running $name in $image"
  container=$(docker create --network none "$image" "/results/$name.json" "$@")
  docker start -a "$container"
  test "$(docker inspect --format '{{.State.ExitCode}}' "$container")" = 0
  docker cp "$container:/results/." "$out/"
  docker rm "$container" >/dev/null
  container=
}
if [[ -n "${SOAK_SECONDS:-}" ]]; then
  if [[ -n "${SOAK_INSTANCES:-}" ]]; then
    name="fair8-pool$SOAK_INSTANCES"
    run_profile "$name" --soak "$SOAK_SECONDS" --apps 8 --instances "$SOAK_INSTANCES" --kernel /bench/fair --label fair
    python3 "$probe/soak_report.py" "$out" "$name"
    echo "Results in $out"
    exit 0
  fi
  case "${SOAK_POLICY:-fair}" in
    fair) cases=(fair6 base6 base8 fair8) ;;
    busy) cases=(base6 busy6 busy8 base8) ;;
    *) echo "SOAK_POLICY must be fair or busy" >&2; exit 1 ;;
  esac
  for case in "${cases[@]}"; do
    variant=${case%?}
    run_profile "$case" --soak "$SOAK_SECONDS" --apps "${case: -1}" --kernel "/bench/$variant" --label "$variant"
  done
  python3 "$probe/soak_report.py" "$out" "${cases[@]}"
  echo "Results in $out"
  exit 0
fi
run_profile single
run_profile pair --neighbors
run_profile grace --crowded --compare /bench/grace --label grace
run_profile recent --crowded --compare /bench/recent --label recent
run_profile busy --crowded --compare /bench/busy --label busy
run_profile pressure8 --pressure
run_profile pressure24 --pressure --admissions 24
run_profile busy2 --crowded --compare /bench/busy --label busy
run_profile busy3 --crowded --compare /bench/busy --label busy
python3 "$probe/summarize.py" --tsv "$out"/{single,pair,grace,recent,busy,pressure8,pressure24,busy2,busy3}.json > "$out/results.tsv"
echo "Results in $out"

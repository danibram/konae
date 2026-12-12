#!/usr/bin/env bash
# Run from a checkout with the original functions-reference/v1 fixture in its history.
set -euo pipefail
cd "$(dirname "$0")/../.."
profile=${1:-reference}
slots=${3:-}
case "$profile" in
  reference|smoke|tuned) ;;
  *) echo "Usage: $0 [reference|smoke|tuned] [output-directory] [worker-slots]" >&2; exit 2 ;;
esac
if [[ -n "$slots" && ! "$slots" =~ ^[1-9][0-9]*$ ]]; then
  echo "worker-slots must be a positive integer" >&2
  exit 2
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# The historical workload was removed in 363b65e1. Only the fixture comes
# from history. Build all three Konae binaries and the CLI from this checkout.
fixture=a72833edb0f769dd1946e7cf0af97038896f532d
mkdir "$work/workload"
git archive "$fixture:spikes/functions-next" -- . ':!results' | tar -xf - -C "$work/workload"
python3 - "$work/workload/run.py" <<'PY'
from pathlib import Path
import sys
driver = Path(sys.argv[1])
source = driver.read_text()
# Keep .git out of the image and use the exact Hono installation locked by Next.
for old, new in [
    ('subprocess.check_output(["git", "rev-parse", "HEAD"], text=True, cwd=ROOT).strip()',
     'os.environ["CHECKOUT_COMMIT"]'),
    ('subprocess.run(["npm", "install", "--no-audit", "--no-fund"], cwd=app, check=True)',
     'shutil.copytree("/next/node_modules/hono", app / "node_modules/hono")'),
]:
    if source.count(old) != 1:
        raise SystemExit("Unexpected reference driver")
    source = source.replace(old, new)
compile(source, str(driver), "exec")
driver.write_text(source)
PY
revision=$(git rev-parse HEAD)
if [[ -n $(git status --porcelain -- kernel-rs src scripts bun.lock package.json) ]]; then
  revision+=-dirty
fi
docker buildx build --load --iidfile "$work/image" --build-context "workload=$work/workload" \
  -f spikes/functions-performance/Dockerfile.next .
image=$(cat "$work/image")
out=${2:-$(mktemp -d /tmp/konae-next.XXXXXX)}
mkdir -p "$out"
out=$(cd "$out" && pwd)
set --
if [[ -n "$slots" ]]; then
  set -- --worker-slots "$slots"
fi
echo "Writing $profile results to $out"
for layout in separate shared; do
  docker run --rm --network none --user "$(id -u):$(id -g)" \
    -e "CHECKOUT_COMMIT=$revision" --mount "type=bind,src=$out,dst=/results" \
    "$image" --profile "$profile" --layout "$layout" --out "/results/$profile-$layout.json" "$@"
done
python3 "$work/workload/summarize.py" "$out/$profile-separate.json" "$out/$profile-shared.json" \
  > "$out/$profile-summary.json"
echo "Verified both layouts. See $out/$profile-summary.json"

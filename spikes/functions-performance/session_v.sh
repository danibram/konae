#!/bin/bash
# usage: session_v.sh <wasm|deno> <tag> <port> <folder>; session.sh with the folder as an argument.
set -euo pipefail
kind=$1 tag=$2 port=$3 folder=$4
R=/private/tmp/konae-fn-measure-run
out=$R/results/$tag
timing=$R/timing/$tag
mkdir -p "$out"
$R/start_kernel.sh "$kind" "$port" "$R/$folder" app_2933b71d-c148-4e76-a50e-d9ba99ed4e58 "$timing"
pid=$(cat "$timing/kernel.pid")
trap 'kill $pid 2>/dev/null || true' EXIT
for i in $(seq 1 400); do
  curl -s -o /dev/null -w "%{http_code}" -H "Host: kamynando2.localhost:$port" "http://127.0.0.1:$port/" 2>/dev/null | grep -q 200 && break
  sleep 0.5
done
cookie="$(tail -1 $R/cookie.txt | awk -F'\t' '{print $6"="$7}')"
body() { curl -s -b "$cookie" -H "Accept: application/json" -H "Host: kamynando2.localhost:$port" "http://127.0.0.1:$port$1"; }
drive() { python3 $R/drive.py --port "$port" --host kamynando2.localhost --cookie $R/cookie.txt "$@"; }
if [ "${SMOKE:-}" = 1 ]; then
  drive --mode read --paths /api/clinic/patients/4 --runs 60 --output "$out/read.json"
  exit 0
fi
body /api/clinic/patients/4 > "$out/body-before.json"
drive --mode read --paths /api/clinic/patients/4 --output "$out/read.json"
drive --mode write --paths /api/clinic/patients/4/archive --output "$out/write.json"
body /api/clinic/patients/4 > "$out/body-after-write.json"
drive --mode alt --paths /api/clinic/patients/4 /api/clinic/dashboard/recent --output "$out/alt.json"
sleep 11
drive --mode read --paths /api/clinic/patients/4 --spacing-ms 0 --warmup 5 --runs 110 --output "$out/read0.json"
sleep 1
ps -o pid,ppid,rss,command -A | awk -v p="$pid" '$2==p' > "$out/workers.txt" || true

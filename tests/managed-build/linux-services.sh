#!/usr/bin/env bash
set -euo pipefail
umask 077

if [[ $# != 3 || ! $1 =~ ^(start|stop)$ || ! $2 =~ ^/var/tmp/konae-managed-[0-9a-f]{12}$ ||
      ! $3 =~ ^[1-9][0-9]{0,4}$ ]] || (( $3 < 1024 || $3 > 65535 )); then
  echo "Usage: $0 start|stop /var/tmp/konae-managed-<12 lowercase hex digits> PORT" >&2
  exit 2
fi
dir=$2
port=$3
if [[ $(id -un) != core || ! -d $dir || -L $dir || ! -O $dir || $(stat -c %a "$dir") != 700 ]]; then
  echo "Run as core with a private directory owned by core." >&2
  exit 2
fi

run=konae-ci47-${dir##*-}
probe=$run-controls.service
owner=$run-owner.service
worker=$run-worker.service

logs() {
  sudo -n journalctl -b --no-pager -n 60 -u "$probe" -u "$owner" -u "$worker" >&2 || true
}

stop() {
  local unit state result=0
  for unit in "$worker" "$owner" "$probe"; do
    state=$(sudo -n systemctl show -p LoadState --value "$unit") || { result=1; continue; }
    if [[ $state != not-found ]]; then
      sudo -n systemctl stop "$unit" || result=1
    fi
  done
  return "$result"
}

if [[ $1 == stop ]]; then
  if [[ ${KONAE_TEST_EXIT:-0} != 0 ]]; then logs; fi
  stop
  exit
fi

mkdir "$dir/data" "$dir/work"
trap 'logs; stop' EXIT
trap 'exit 1' HUP INT TERM
tools=("$dir"/{konae,functions-runner-wasm,functions-prepare,build-cli})
chmod 700 "${tools[@]}"
if [[ -e /sys/fs/selinux/enforce ]]; then
  sudo -n chcon -h -t bin_t "${tools[@]}"
fi

transient=(sudo -n systemd-run --collect -p PrivateMounts=yes)
# PrivateTmp hides the staged script under /var/tmp. Pass it on stdin.
"${transient[@]}" --unit="$probe" --wait -p "StandardInput=file:$dir/linux-controls.sh" \
  -p Delegate=yes -p PrivateTmp=yes -p RuntimeMaxSec=45 \
  /usr/bin/bash -s

service=("${transient[@]}" --service-type=exec --uid=core
  -p UMask=0077 -p RuntimeMaxSec=30min -p TimeoutStopSec=30s)
"${service[@]}" --unit="$owner" \
  /usr/bin/sh "$dir/linux-installation.sh" konae "$dir/data" "$port"

url=http://127.0.0.1:$port
http=(curl --noproxy '*' -fs)
deadline=$((SECONDS + 60))
# Confirm the unit owns the listener before creating a disposable owner.
pid=$(systemctl show -p MainPID --value "$owner")
until ss -H -ltnp "sport = :$port" | grep -F "pid=$pid," >/dev/null &&
  "${http[@]}" --max-time 2 "$url/_konae/health" >/dev/null; do
  if (( SECONDS >= deadline )) || ! systemctl is-active --quiet "$owner"; then
    echo "The owner failed to start on $url." >&2
    exit 1
  fi
  sleep .5
done

# The owner initializes jobs.sqlite before accepting requests.
"${service[@]}" --unit="$worker" -p 'Delegate=cpu memory pids' \
  -p TasksMax=288 -p MemoryMax=5G -p MemorySwapMax=0 -p KillMode=mixed \
  -p CapabilityBoundingSet=CAP_SYS_ADMIN -p AmbientCapabilities=CAP_SYS_ADMIN -p NoNewPrivileges=yes \
  -E KONAE_MANAGED_BUILDS=1 -E "KONAE_DATA_DIR=$dir/data" \
  -E "KONAE_BUILD_CLI=$dir/build-cli" -E "KONAE_BUILD_TOOLCHAIN_DIR=$dir/worker-cache" \
  -E "KONAE_BUILD_WORK_DIR=$dir/work" "$dir/konae" build-worker

"${http[@]}" -S --max-time 15 -c "$dir/cookies" -o /dev/null "$url/_konae/owner/signup" \
  --json @- <<JSON
{"email":"$run@example.test","password":"$(< /proc/sys/kernel/random/uuid)","setupKey":"local-development-key"}
JSON

deadline=$((SECONDS + 45))
while (( SECONDS < deadline )) && systemctl is-active --quiet "$worker" && systemctl is-active --quiet "$owner"; do
  if "${http[@]}" -S --max-time 3 -b "$dir/cookies" "$url/mcp" \
    -H 'MCP-Protocol-Version: 2025-11-25' -H 'Accept: application/json, text/event-stream' \
    --json '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"session_inspect","arguments":{}}}' |
    jq -e '.result.structuredContent.result.buildWorkerAvailable == true' >/dev/null; then
    trap - EXIT
    echo "The owner and build worker are ready on $url."
    exit 0
  fi
  sleep .5
done
echo "The owner did not report a live build worker profile." >&2
exit 1

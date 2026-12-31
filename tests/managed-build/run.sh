#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../.."
suite=tests/managed-build
machine=${KONAE_TEST_MACHINE:-podman-machine-default}
release_only=false
if [[ ${1:-} == --release-only ]]; then
  release_only=true
  report=${2:?Missing JUnit output path}
fi
required=(podman jq bun)
if ! $release_only; then required+=(ssh node tar curl shasum); fi
for tool in "${required[@]}"; do
  command -v "$tool" >/dev/null || { echo "Install $tool to run test:managed." >&2; exit 1; }
done
if ! $release_only && [[ ! -x node_modules/.bin/playwright ]]; then
  echo "Run bun install --frozen-lockfile first." >&2
  exit 1
fi
state=$(podman machine inspect "$machine" --format '{{.State}}')
if [[ $state != running ]]; then
  echo "Start the Fedora ARM64 VM with podman machine start $machine." >&2
  exit 1
fi
unset CONTAINER_HOST
export CONTAINER_CONNECTION="$machine" KONAE_TEST_ENGINE=podman
run=$(bun -e 'console.log(crypto.randomUUID().replaceAll("-", "").slice(0,12))')
export KONAE_TEST_RUN="$run"
remote=/var/tmp/konae-managed-$run
work=$(mktemp -d "$HOME/.konae-managed.XXXXXXXX")
tools=$work/tools
tunnel=
staged=false
started=false
cleanup() {
  local result=$?
  trap - EXIT
  trap '' HUP INT TERM
  set +e
  if [[ -n $tunnel ]]; then
    kill "$tunnel" 2>/dev/null
    wait "$tunnel" 2>/dev/null
  fi
  if $started; then
    "${vm[@]}" "KONAE_TEST_EXIT=$result bash $remote/linux-services.sh stop $remote $port" || result=1
  fi
  if $staged; then
    "${vm[@]}" "rm -rf -- $remote" || result=1
  fi
  podman rm -f --ignore --filter "label=konae.managed=$run" >/dev/null || result=1
  for volume in "konae-ci47-bun-$run" "konae-ci47-node-$run"; do
    if podman volume exists "$volume"; then
      podman volume rm "$volume" >/dev/null || result=1
    fi
  done
  rm -rf -- "$work" || result=1
  exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

if $release_only; then
  "$suite/linux-tools.sh" "$tools" wasm
  "$suite/linux-release-test.sh" "$tools" --no-worker --reporter=junit --reporter-outfile=/reports/release.xml
  cp "$tools/reports/release.xml" "$report"
  exit 0
fi

echo "Checking $machine"
config=$(podman machine inspect "$machine" --format '{{json .SSHConfig}}')
ssh_port=$(jq -er .Port <<<"$config")
key=$(jq -er .IdentityPath <<<"$config")
user=$(jq -er .RemoteUsername <<<"$config")
host_key=$(podman machine ssh "$machine" 'cat /etc/ssh/ssh_host_ed25519_key.pub')
printf '[127.0.0.1]:%s %s\n' "$ssh_port" "$host_key" >"$work/known_hosts"
ssh_opts=(-F /dev/null -p "$ssh_port" -i "$key" -o BatchMode=yes -o IdentitiesOnly=yes
  -o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$work/known_hosts" -o ConnectTimeout=10)
vm=(ssh "${ssh_opts[@]}" "$user@127.0.0.1")
# shellcheck disable=SC2016
"${vm[@]}" 'set -e; test "$(uname -m)" = aarch64; test "$(cat /proc/1/comm)" = systemd
  test -x /usr/bin/bwrap; test -f /sys/fs/cgroup/cgroup.controllers; sudo -n true' ||
  { echo "Use a Fedora CoreOS ARM64 machine with systemd, cgroup v2, bubblewrap and passwordless sudo." >&2; exit 1; }

echo 'Building the Linux binaries and checking the Wasm tools'
"$suite/linux-tools.sh" "$tools" both
echo 'Building the fixture and testing HTTP access'
mkdir "$work/app"
cp -R "$suite/fixture/app" "$work/app/"
jq --slurpfile package package.json '.kernel = $package[0].version' "$suite/fixture/konae.json" >"$work/app/konae.json"
bun x bun@1.5.0 scripts/konae.ts build --dir "$work/app"
"$suite/linux-handler.sh" "$tools" "$work/app"

echo 'Compiling the Linux CLI and testing publication and transfer'
"$suite/linux-release-test.sh" "$tools"
echo 'Preparing the worker toolchain'
cache=${KONAE_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/konae}
KONAE_CACHE_DIR="$cache" bun x bun@1.5.0 scripts/konae.ts build-profile --verify-toolchain >"$work/profile"
mkdir -p "$tools/worker-cache/toolchain"
for digest in $(jq -er '.imageDigest, .tools.bun, .tools.npmTools, .tools.guestTools' "$work/profile"); do
  cp "$cache/toolchain/$digest" "$tools/worker-cache/toolchain/"
done
cp "$suite"/linux-{controls,installation,services}.sh "$tools/"
"${vm[@]}" "mkdir -m 700 $remote"
staged=true
COPYFILE_DISABLE=1 tar --no-xattrs --no-acls -C "$tools" -cf - konae functions-prepare functions-runner-wasm build-cli worker-cache \
  linux-{controls,installation,services}.sh | "${vm[@]}" "tar -xf - -C $remote"

read -r port editor_port < <(bun -e '
  const listen = () => Bun.listen({ hostname: "127.0.0.1", port: 0, socket: { data() {} } });
  const a = listen(), b = listen();
  console.log(a.port, b.port);
  a.stop(); b.stop();')
echo 'Testing Linux limits and starting the disposable installation'
started=true
"${vm[@]}" "bash $remote/linux-services.sh start $remote $port"
ssh "${ssh_opts[@]}" -N -o ExitOnForwardFailure=yes -L "127.0.0.1:$port:127.0.0.1:$port" "$user@127.0.0.1" &
tunnel=$!
url=http://127.0.0.1:$port
for attempt in {1..20}; do
  kill -0 "$tunnel"
  if curl --noproxy '*' -fs --max-time 3 "$url/_konae/health" >/dev/null; then break; fi
  if [[ $attempt == 20 ]]; then echo "The tunnel to $url did not open." >&2; exit 1; fi
  sleep .5
done
echo 'Testing the editor with the managed build worker'
unset KONAE_MANAGED_EDITOR_URL
KONAE_MANAGED_KERNEL_URL="$url" KONAE_MANAGED_EDITOR_PORT="$editor_port" \
  node_modules/.bin/playwright test --config playwright.managed.config.ts "$@"

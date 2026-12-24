#!/usr/bin/env bash
# Run the Kernel tests that need a real worker with the policy and capabilities of the published images.
set -euo pipefail
binary=$(realpath "$1")
tools=$(realpath "$2")
if [[ $(uname -s) != Linux || $(id -u) != 0 ]]; then
  echo "Run this script as root on Linux" >&2
  exit 2
fi
kernel=${SUDO_UID:-10001}:${SUDO_GID:-10001}
worker=10002
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
chmod 755 "$scratch"
# The worker changes its UID before exec, so its binary needs a path that UID can reach.
install -m 755 "$tools/konae-functions-runner-wasm" "$tools/konae-functions-prepare" "$scratch"
install -d -m 700 -o "${kernel%:*}" -g "${kernel#*:}" "$scratch/cache" "$scratch/home"

run_tests() {
  local minimum=$1 log=$scratch/log passed
  shift
  setpriv --reuid="${kernel%:*}" --regid="${kernel#*:}" --clear-groups --bounding-set=-all,+setuid,+setgid,+kill \
    --inh-caps=+setuid,+setgid,+kill --ambient-caps=+setuid,+setgid,+kill --no-new-privs \
    env -u KONAE_FUNCTIONS_DEVELOPMENT HOME="$scratch/home" KONAE_FUNCTIONS_RUNNER_KIND=wasm \
    KONAE_FUNCTIONS_UID="$worker" KONAE_FUNCTIONS_GID="$worker" \
    KONAE_FUNCTIONS_RUNNER="$scratch/konae-functions-runner-wasm" \
    KONAE_TEST_FUNCTION_WORKER="$scratch/konae-functions-runner-wasm" \
    KONAE_FUNCTIONS_PREPARER="$scratch/konae-functions-prepare" KONAE_FUNCTIONS_WASM_CACHE="$scratch/cache" \
    "$binary" "$@" --ignored --test-threads=1 2>&1 | tee "$log"
  passed=$(sed -nE 's/^test result: ok\. ([0-9]+) passed;.*/\1/p' "$log")
  if (( ${passed:-0} < minimum )); then
    echo "Ran ${passed:-0} tests and needs at least $minimum" >&2
    exit 1
  fi
}

run_tests 5 real_
run_tests 2 functions_export_import_executes_the_published_bundle_with_imported_identity \
  completed_function_calls_have_one_daily_count

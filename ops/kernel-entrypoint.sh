#!/bin/sh
set -eu
case "${0##*/}" in
  konae-entrypoint|konae-entrypoint.sh)
    data="${KONAE_DATA_DIR:-/data}"
    set -- /usr/local/bin/konae "$@"
    ;;
  *)
    data="${KONAE_DATA_DIR:-/kernel}"
    set -- /usr/local/lib/konae/kernel "$@"
    ;;
esac
export KONAE_FUNCTIONS_RUNNER="${KONAE_FUNCTIONS_RUNNER:-/usr/local/lib/konae/functions-runner-wasm}"
export KONAE_FUNCTIONS_WASM_CACHE="${KONAE_FUNCTIONS_WASM_CACHE:-$data/.konae/wasm-cache}"
export KONAE_FUNCTIONS_PREPARER="${KONAE_FUNCTIONS_PREPARER:-/usr/local/lib/konae/functions-prepare}"
if [ "$(id -u)" = 0 ]; then
  if [ "$1" = /usr/local/bin/konae ]; then
    owner=konae:konae
    mkdir -p "$data"
    chown "$owner" "$data"
  else
    mkdir -p "$data/apps"
    owner="$(stat -c %u:%g "$data"/apps/*/ 2>/dev/null | head -n 1 || true)"
    case "$owner" in ""|0:*) owner=10001:10001 ;; esac
    chown "$owner" "$data" "$data/apps"
  fi
  chmod 0700 "$data"
  export HOME="$data"
  cache=$KONAE_FUNCTIONS_WASM_CACHE
  case "$cache" in
    "$data/.konae/wasm-cache")
      install -d -m 0700 -o "${owner%%:*}" -g "${owner##*:}" "$data/.konae" "$cache" || true ;;
    /*) install -d -m 0700 -o "${owner%%:*}" -g "${owner##*:}" "$cache" || true ;;
  esac
  if [ "${KONAE_FUNCTIONS_DEVELOPMENT:-0}" != "1" ]; then
    exec setpriv --reuid="${owner%%:*}" --regid="${owner##*:}" --clear-groups \
      --bounding-set=-all,+setuid,+setgid,+kill \
      --inh-caps=+setuid,+setgid,+kill --ambient-caps=+setuid,+setgid,+kill \
      -- "$@"
  fi
  exec setpriv --reuid="${owner%%:*}" --regid="${owner##*:}" --clear-groups --inh-caps=-all -- "$@"
fi
exec "$@"

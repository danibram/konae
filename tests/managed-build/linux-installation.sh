#!/bin/sh
set -eu

if [ "$#" != 3 ]; then
  echo "Usage: $0 kernel|konae PRIVATE_DATA_DIR LOOPBACK_PORT" >&2
  exit 2
fi
case "$1" in
  kernel) ;;
  konae) export KONAE_MANAGED_BUILDS=1 KONAE_REVIEW_DOMAIN=review.localhost ;;
  *) exit 2 ;;
esac
test "$(uname -s)" = Linux
test "$(id -u)" -ne 0
case "$2" in /*) ;; *) echo "Use an absolute data directory" >&2; exit 2 ;; esac
tools=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
umask 077
mkdir -p "$2/.konae/wasm-cache"
export KONAE_DATA_DIR="$2" KONAE_KERNEL_PORT="$3" KONAE_BIND=127.0.0.1
export KONAE_PUBLIC_ORIGIN="http://127.0.0.1:$3" KONAE_HOST_SUFFIX=localhost
export KONAE_MAIL_TRANSPORT=development KONAE_SETUP_KEY=local-development-key
export KONAE_FUNCTIONS_DEVELOPMENT=1 KONAE_FUNCTIONS_RUNNER_KIND=wasm
export KONAE_FUNCTIONS_RUNNER="$tools/functions-runner-wasm"
export KONAE_FUNCTIONS_PREPARER="$tools/functions-prepare"
export KONAE_FUNCTIONS_WASM_CACHE="$2/.konae/wasm-cache"
exec "$tools/$1"

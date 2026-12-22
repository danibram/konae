#!/usr/bin/env bash
set -euo pipefail
suite=$1
minimum=$2
shift 2
case "$suite" in
  kernel) cd "$GITHUB_WORKSPACE/kernel-rs/kernel" ;;
  backup|durable_sqlite) cd "$GITHUB_WORKSPACE/kernel-rs/backup" ;;
  *) exit 2 ;;
esac
log=$(mktemp)
trap 'rm -f "$log"' EXIT
"$CARGO_TARGET_DIR/release/deps/$suite-tests" "$@" | tee "$log"
passed=$(sed -nE 's/^test result: ok\. ([0-9]+) passed; 0 failed; 0 ignored;.*/\1/p' "$log")
if (( ${passed:-0} < minimum )); then
  echo "$suite ran ${passed:-0} tests and needs at least $minimum" >&2
  exit 1
fi

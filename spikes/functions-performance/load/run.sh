#!/usr/bin/env bash
# Usage: run.sh BINARIES RESULTS [bench.py options]
# BINARIES is a directory with the Linux kernel, runners and preparer. Dockerfile.binaries builds it.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
binaries=$(cd "$1" && pwd)
mkdir -p "$2"
results=$(cd "$2" && pwd)
shift 2
image=$(docker build -q -t konae-load -f "$here/Dockerfile" "$here/../../..")
# SYS_PTRACE lets the driver read the memory maps of workers that run as another user.
exec docker run --rm --init --network none --cap-add SYS_PTRACE -v "$binaries:/bench:ro" -v "$here:/bench-src:ro" \
  -v "$results:/results" "$image" "$@"

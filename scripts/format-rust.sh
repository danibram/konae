#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
git ls-files -z '*.rs' | xargs -0 rustup run "${RUSTUP_TOOLCHAIN:-1.91.0}" rustfmt "$@"

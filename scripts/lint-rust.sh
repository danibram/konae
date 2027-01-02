#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-1.91.0}" cargo clippy --locked --manifest-path kernel-rs/Cargo.toml --workspace --all-targets "$@" -- -D warnings

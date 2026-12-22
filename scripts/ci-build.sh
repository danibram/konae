#!/usr/bin/env bash
set -euo pipefail
cd kernel-rs
out=target/release
tests() {
  local name=$1
  shift
  local exe
  exe=$(cargo test --release --locked --no-run --message-format=json "$@" |
    jq -ser '[.[] | select(.reason == "compiler-artifact" and .profile.test and .executable) | .executable]
      | if length == 1 then .[0] else error("Expected one test executable") end')
  if [[ $GITHUB_EVENT_NAME != push ]]; then cp "$exe" "$out/deps/$name-tests"; fi
}
case "$1" in
  bins)
    cargo build --release --locked --bins
    files=("$out/kernel" "$out/konae") ;;
  kernel)
    tests kernel -p kernel --lib
    files=("$out/deps/kernel-tests") ;;
  backup)
    tests backup -p konae-backup --features s3 --lib
    tests durable_sqlite -p konae-backup --features s3 --test durable_sqlite
    files=("$out/deps/backup-tests" "$out/deps/durable_sqlite-tests") ;;
  deno)
    cargo build --release --locked --manifest-path functions-runner/Cargo.toml
    files=(functions-runner/target/release/konae-functions-runner) ;;
  wasm)
    out=functions-runner-wasm/target/release
    functions-runner-wasm/linux-cargo.sh test --release --locked --no-run --message-format=json |
      jq -r 'select(.reason == "compiler-artifact" and .profile.test and .executable) | [.target.name, .executable] | @tsv' > "$RUNNER_TEMP/wasm-tests"
    if [[ $GITHUB_EVENT_NAME == push ]]; then exit 0; fi
    while read -r name exe; do
      cp "$exe" "$out/deps/$name-tests"
    done < "$RUNNER_TEMP/wasm-tests"
    files=("$out/deps/"*-tests "$out/konae-functions-runner-wasm") ;;
  *) exit 2 ;;
esac
if [[ $GITHUB_EVENT_NAME != push ]]; then
  tar -cf "$RUNNER_TEMP/$1.tar" "${files[@]}"
fi

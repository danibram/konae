#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
node_modules/.bin/tsc -b
bun test scripts/domain-map.test.ts scripts/inventory-policy.test.ts src/lib/module-state.test.ts \
  src/lib/sql-tokens.test.ts src/sdk/contract.test.ts src/kernel/sql-rules.test.ts src/agent/gate.test.ts

log=$(mktemp)
trap 'rm -f "$log"' EXIT
cases=(
  module_cases_match_the_editor_answers
  release_module_use_order_matches_the_shared_case
  statements_and_schemas_are_refused_with_the_editors_words
)
cargo test --locked --manifest-path kernel-rs/Cargo.toml -p kernel --lib -- "${cases[@]}" | tee "$log"
for case_name in "${cases[@]}"; do
  grep -Fq "::$case_name ... ok" "$log" || { echo "Missing Kernel contract test: $case_name" >&2; exit 1; }
done

#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
log=$(mktemp)
trap 'rm -f "$log"' EXIT
cases=(
  every_code_in_the_table_has_a_case
  manual_schedule_hands_off_its_notice_without_a_worker_or_restart
  module_cases_match_the_editor_answers
  module_set_refuses_invalid_changes_without_saving_them
  module_set_keeps_actions_on_for_enabled_dependents
  module_set_keeps_modules_used_by_published_actions
  set_then_read_returns_the_change_and_rejects_a_stale_expected_state
  release_module_use_order_matches_the_shared_case
  statements_and_schemas_are_refused_with_the_editors_words
)
(
  node_modules/.bin/tsc -b --incremental
  cargo test --locked --manifest-path kernel-rs/Cargo.toml -p kernel --lib -- "${cases[@]}" | tee "$log"
) &
checks=$!

status=0
bun test --timeout 30000 scripts/domain-map.test.ts scripts/inventory-policy.test.ts src/lib/module-state.test.ts \
  examples/replay-support.test.ts scripts/package-files.test.ts src/runtime/functions-build.test.ts \
  src/kernel/refusal.test.ts src/lib/sql-tokens.test.ts src/sdk/contract.test.ts src/kernel/sql-rules.test.ts src/agent/gate.test.ts || status=$?
wait "$checks" || status=$?
if (( status != 0 )); then exit "$status"; fi

for case_name in "${cases[@]}"; do
  grep -Fq "::$case_name ... ok" "$log" || { echo "Missing Kernel contract test: $case_name" >&2; exit 1; }
done

# Durable wake phase 2 evidence

Base ref: `53111a7b4de338752d21c67ff9609c923f9ecb50`. Worktree changes are limited to `tests/smoke/durable-wakes.py`, this report, and evidence under `tests/smoke/artifacts/durable-wakes-phase2/`. No production files changed. The original red JSON and logs remain in the artifact directory.

The smoke uses synthetic accounts and payloads with a disposable local MinIO bucket created by `tests/smoke/with-minio.py`. S3 cuts are correlated to an app segment PUT. The after cut records a successful MinIO head response and drops it before the client receives it; each request is checked as still pending when the gate fires. File intake also records app SQLite rows and reads through `photos.read` after restart.

## Commands

The complete correlated matrix was run with:

```sh
python3 tests/smoke/run-durable-wakes-matrix.py --binary "$PWD/kernel-rs/target/debug/konae" --kernel-cli "$PWD/kernel-rs/target/debug/kernel" --functions-runner "$PWD/kernel-rs/functions-runner/target/debug/konae-functions-runner" --typst /opt/homebrew/bin/typst --output /private/tmp/konae-durable-wakes-correlated
```

Its JSON and logs are copied as `correlated-*` artifacts. Notices before/after and Documents before/after passed with segment-correlated cuts and post-restart read-backs. The previous notices/documents red artifacts are retained as historical evidence; they were caused by head PUTs that had not been correlated to an app segment.

The File intake cases were then run with an explicit successful seed so lazy schema creation could not be mistaken for the intake-version transaction:

```sh
PATH=/private/tmp/konae-durable-minio:$PATH python3 tests/smoke/with-minio.py python3 tests/smoke/durable-wakes.py --binary "$PWD/kernel-rs/target/debug/konae" --kernel-cli "$PWD/kernel-rs/target/debug/kernel" --functions-runner "$PWD/kernel-rs/functions-runner/target/debug/konae-functions-runner" --typst /opt/homebrew/bin/typst --evidence /private/tmp/konae-durable-wakes-intake-seeded-final.jsonl --case file-intake-before --case file-intake-after
```

Exit status: `0`; final JSON reports `"failures": []`. The exact output is `file-intake-seeded-final.jsonl`; process and restart logs are `file-intake-seeded-*-*.log`.

## File intake finding

The earlier cold-fixture File intake after-cut was a false positive, not a confirmed production loss. On a fresh app, `accept` first creates `__konae_intake_*` tables through a separate durable write. The gate matched that schema segment and its following head. At that point there was no intake version, job, or wake to recover. The cold trace is preserved in `file-intake-cold-fixture.jsonl`; the earlier reported red remains untouched in `correlated-file-intake-after-cold.jsonl` and the original `file-intake-after.jsonl`.

The corrected fixture commits and drains a seed intake through `kernel test intake`, verifies its completed job, empty wake, and `photos.read` result, then runs both cuts:

- Before: at the correlated gate, SQLite showed `before.bin`, its job was pending, and the File intake wake existed. The head request was stopped before reaching MinIO. After SIGKILL and restart, `before.bin` was absent, the normal read returned only the seed row, and the wake was retired.
- After: at the correlated gate, SQLite showed `after.bin`, its job was pending, and the wake existed. MinIO returned `200` for the segment and `200` for the app head with `response_dropped=true`. After SIGKILL and restart, SQLite showed one `after.bin` version with job `done`, attempt `1`; authenticated `photos.read` returned the seed and `after.bin` versions once each; the wake was gone.

This confirms replay through `commit_blob_change` for the exercised File intake case. No production correction is proposed from this evidence. The intermediate seeded run initially failed because the assertion expected no pre-existing `photos.read` rows; it was corrected to compare against the seed baseline without relaxing the after-cut expectation.

## Remaining case

The correlated cron-after-claim result remains red and is not claimed as passed. The observed slot was `29949905`; the after-restart app table still contained only prior slot `29949904`, while Usage recorded `scheduled_runs=[("ok",0)]` in the same UTC minute. The recorded cut was after an app segment PUT and before the matching app-head upload was confirmed. See `correlated-cron.jsonl`; investigation is pending outside this File intake finding.

Calls and routes continue to use `tests/smoke/durable-catalog.py`; the prior recorded run passed. The narrowed final command above did not rerun that suite or the cron case. No `__pycache__` is included.

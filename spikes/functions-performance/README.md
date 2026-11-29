# Functions performance measurement

These files produced the numbers in [Functions performance](../../docs/architecture/functions-performance.md).

`instrumentation.diff` applies to `e0ff4d1e`. It adds `KONAE_TIMING_DIR`, which makes the Kernel and each worker append JSONL timing marks on the client's monotonic clock. Build the Kernel, the StarlingMonkey runner and the deno_core runner in release with it applied.

The scripts expect the run directory `/private/tmp/konae-fn-measure-run` and the checkout `/private/tmp/konae-fn-measure`. `start_kernel.sh` starts `konae dev` on an app folder with one runner. `session_v.sh` runs the read, write, alternating and back-to-back cases against one folder. `batch_trie.sh` interleaves the sessions. `analyze.py` joins each sample with its marks, and `agg_trie.py` prints the table. `build_server.ts` runs the server half of `buildLocal` to rebuild a folder's bundles. `routes.py` compares status and body for every declared route.

`results/` holds the per-sample JSON of the batch in the document. Response bodies are left out because they hold the app's rows.

## Linux

`linux-vm-2026-11-29.json` records the aggregated LinuxKit VM samples from `6fc7f56f`. The three runner sessions used Kaminando with Hono 4.13.13 and `TrieRouter`. The three paired MinIO sessions are `s3-on-1` through `s3-on-3` and `s3-off-4` through `s3-off-6`. The earlier off-only sessions used a different measurement window.

On native Linux, after building the packaged Kernel image with both runners, run `python3 spikes/functions-performance/linux.py --image <kernel-image> --out /tmp/functions-performance.json`. The driver builds a synthetic app with two distinct Hono bundles. It creates separate SQLite databases for the two runners, alternates the measurement order, verifies each increment, and saves all HTTP samples before checking the ADR limits. StarlingMonkey runs with Docker's default security profiles. Deno uses the cgroup configuration from the Kernel entrypoint.

`native-linux-2026-11-29/` holds the amd64 and arm64 samples from the [Ubuntu 24.04 workflow](https://github.com/danibram/konae/actions/runs/46317943189). Durations are in milliseconds. The `git` field identifies the CI checkout.

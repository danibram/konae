# Functions performance measurement

These files produced the numbers in [Functions performance](../../docs/architecture/functions-performance.md).

`instrumentation.diff` applies to `e0ff4d1e`. It adds `KONAE_TIMING_DIR`, which makes the Kernel and each worker append JSONL timing marks on the client's monotonic clock. Build the Kernel, the StarlingMonkey runner and the deno_core runner in release with it applied.

The scripts expect the run directory `/private/tmp/konae-fn-measure-run` and the checkout `/private/tmp/konae-fn-measure`. `start_kernel.sh` starts `konae dev` on an app folder with one runner. `session_v.sh` runs the read, write, alternating and back-to-back cases against one folder. `batch_trie.sh` interleaves the sessions. `analyze.py` joins each sample with its marks, and `agg_trie.py` prints the table. `build_server.ts` runs the server half of `buildLocal` to rebuild a folder's bundles. `routes.py` compares status and body for every declared route.

`results/` holds the per-sample JSON of the batch in the document. Response bodies are left out because they hold the app's rows.

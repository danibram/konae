# Functions performance

The [Linux copy-on-write benchmark](../../spikes/functions-performance/concurrency/cow.md) compares loading initial memory from the inherited descriptor against copying it for each request. It covers HTTP reads against Next.js, Linux without page scanning and isolation across six apps.

The [SpiderMonkey heap experiment](../../spikes/functions-performance/concurrency/spidermonkey.md) compares GC counters, snapshot writes and HTTP reads with a smaller nursery during initialization.

The [StarlingMonkey snapshot measurements](../../spikes/functions-performance/concurrency/estado-inicial.md) count active data bytes per instance and compare warm HTTP reads before and after trimming whitespace from the adapters.

The [JavaScript state restoration experiment](../../spikes/functions-performance/concurrency/restauracion.md) measures instance creation and teardown separately from HTTP reads with two, four and eight workers.

The [Linux worker pool comparison](../../spikes/functions-performance/concurrency/reparto.md) measures worker starts, throughput and latency for six and eight active apps. The [read benchmark](../../spikes/functions-performance/concurrency/lecturas.md) compares public and authenticated reads against Next.js with 20 and 200 rows per response. The [StarlingMonkey adapter test](../../spikes/functions-performance/concurrency/adaptador.md) isolates header processing on short reads.

Use the [Docker benchmark](../../spikes/functions-performance/next-docker.sh) to compare HTTP reads, writes and uploads against the same app and data. The reference also runs with one Wasm component shared across the same Function declarations.

The [Next.js comparison](functions-next-comparison.md) covers local SQLite reads and writes with two and eight worker slots on Linux. It also preserves the original macOS measurements for admission under load and Files uploads.

The [comparison with 0.13.0](functions-release-comparison.md) repeats the reference on Linux and measures grouped writes against MinIO. It also compares preparation for separate and shared Function entries.

A warm StarlingMonkey request for a Kaminando read took 35 to 50 ms, against 11 to 29 ms on deno_core. Almost all of it was Hono rebuilding its router in every request. Building the router at the top level of the module removes that work. Each request still starts in a fresh instance and keeps durable state in SQLite.

## Run the paired HTTP benchmark

The benchmark needs a checkout with Git history, Python 3 and Docker Buildx. Run each profile from the repository root.

```sh
bash spikes/functions-performance/next-docker.sh smoke
bash spikes/functions-performance/next-docker.sh reference
bash spikes/functions-performance/next-docker.sh tuned
bash spikes/functions-performance/next-docker.sh reference /tmp/konae-eight-workers 8
```

The optional third argument overrides `KONAE_FUNCTIONS_APP_SLOTS` for the benchmark Deployment. The last example raises the limit from two workers to eight. The reference profile still admits eight requests per Deployment. The [limit on concurrent mutations](../functions.md#separate-limits) rises from one to four. The installation shares its eight workers across Deployments by default.

The script extracts only the [original fixture at a72833ed](https://github.com/danibram/konae/tree/a72833ed/spikes/functions-next) from local Git history. It builds the Kernel, runner and preparer from the working tree and runs the current CLI. Both apps use Hono 4.13.13 from the Next.js lockfile. The image builds Next.js 16.4.6 on Node 26.0.0. Each layout runs both servers and the client on loopback inside one container with external networking disabled. Konae uses the development worker policy. The build needs network access.

The smoke profile runs one short round. The reference profile runs five paired rounds at concurrency 1 and 8. The tuned profile runs record operations at concurrency 24 with four worker slots and 32 admissions. Pass an output directory as the second argument or use the temporary directory printed by the script. Each profile writes the raw samples for both layouts and a summary with refusal counts, throughput, p50, p95 and p99. Check the binary digests when comparing dirty checkouts.

## Warm StarlingMonkey worker and preparation costs

On macOS arm64, a warm GET returning 20 synthetic rows went from 1.43 ms to 1.31 ms. Rotating through six separately mapped copies of the same handler took 6.32 ms before and 1.56 ms after. These measurements cover the Rust executor, IPC, a fresh Wasm Store and the JS handler. The Action callback returns fixed rows in memory. HTTP, authentication, SQLite, admission and Usage are outside the measurement.

Each cell shows p50 / p95 in milliseconds, taking the median of each percentile over five sessions per build. The run alternated release builds of the runner and preparer from `2d89a12d` and this change, using the same executor and cached, digest-checked engine, adapter and Wizer binaries. It used the local development policy and one request in flight. Each case measured 500 calls after 50 warmups for a single entry, or 120 after six warmups for rotating entries. Every call checked the actor, output and isolation of a mutable global and byte array.

| Case | One entry before | One entry after | Six entries before | Six entries after |
| --- | ---: | ---: | ---: | ---: |
| GET returning the actor | 1.22 / 1.44 | 1.08 / 1.21 | 5.73 / 6.95 | 1.28 / 1.45 |
| GET with one Action | 1.43 / 1.53 | 1.31 / 1.41 | 6.32 / 7.33 | 1.56 / 1.73 |
| POST reading JSON with one Action | 1.68 / 1.86 | 1.50 / 1.66 | 6.75 / 8.04 | 1.75 / 1.95 |

The fixture's native component shrank from 42.7 to 27.4 MiB by omitting Wasmtime's native address map. Native trap diagnostics lose Wasm instruction offsets. JavaScript exception messages and portable stack frames remain available. Six entries now fit the default 176 MiB mapping budget on this machine, reducing loads from 378 to six per session including warmups. The gain depends on component size, target and access order. Identical bundles that already share one cache object follow the single-entry case.

The preparer combines adjacent writes in the Wizer snapshot across gaps of up to 64 zero bytes. This reduced the main module from 10,000 initializers to about 960 and added about 140 KiB to the portable component. Each request still gets its own Store. Cancellation and EOF interrupt Wasm directly, so the fallback watchdog sleeps until its deadline instead of waking every 2 ms.

For an uncached bundle, median preparation plus native compilation fell from 13.57 s to 5.02 s across three paired trials per build. The Kernel allows Wasmtime up to four compiler threads per job, capped at the available parallelism. Only the preparer's one-time initialization check skips optimization. The serving compiler retains its normal optimizations. This change invalidates the preparation cache on upgrade. These build times are separate from the first request on a prepared worker.

To repeat the probe with a release preparer built from the same checkout, run the following from the repository root. The first timing includes worker startup. Use separate invocations of the preparer's `prepare` and runner's `--compile-component` commands to isolate compilation costs.

```sh
export KONAE_FUNCTIONS_PREPARER="$PWD/kernel-rs/functions-prepare/target/release/konae-functions-prepare"
RAYON_NUM_THREADS=4 cargo test --release --locked \
  --manifest-path kernel-rs/functions-runner-wasm/Cargo.toml \
  --test worker_isolation warm_worker_latency -- --ignored --nocapture
```

## Shared Hono component on macOS arm64

A follow-up combined random forwarding, streaming allocation changes and data compaction in one decode and encode pass. The one-time initialization check also skips the native address map. With the shared entry from `functions-reference/v1`, median preparation time fell from 3.284 to 3.127 seconds and median peak preparer RSS from 987.4 to 937.8 MiB. These are five alternating pairs with four compiler threads and cached engine, adapter and Wizer assets. They exclude native compilation and worker startup. The baseline already included snapshot compaction and parallel compilation.

The Wasm imports for digest, sign and verify now borrow input bytes during the synchronous operation. Key import still owns and clears its copy. Five alternating sessions showed little change in warm latency. The public read returned 20 verified rows from 12,544 SQLite records in 1.37 ms p50. Receiving and hashing 2 MiB took 8.89 ms p50, compared with 8.95 ms before borrowing. Each session measured 200 reads after 20 warmups and 30 digests after five warmups at concurrency one. The probe used the Rust executor and a prepared SQLite statement in the Action callback. It excluded the Kernel HTTP server, admission, authentication and Usage. These numbers cannot establish a Next.js HTTP performance ratio.

## Where a warm request spends its time

The measurement used release builds of the Kernel, the StarlingMonkey runner and the deno_core runner from `e0ff4d1e` on an Apple M3 Pro. The app was the four-function Kaminando split. Temporary marks in the Kernel and the runner shared the client's monotonic clock, and every sample's phases added up to its HTTP time.

| Phase of a `patients` read on StarlingMonkey | Median, ms |
| --- | ---: |
| Kernel before the worker | 2.1 |
| Drop the previous request's Store | 0.22 |
| Instantiate from the prepared component | 0.75 |
| JavaScript before the first action | 31.7 |
| Two Server Actions | 1.8 |
| JavaScript after the last action | 0.9 |
| Response | 0.41 |

Running the handler twice inside one request took 41 ms for the first pass and 0.88 ms for the second. Calling `app.router.match` alone took 39 to 41 ms. Hono's default `SmartRouter` builds `RegExpRouter` on the first match. With Kaminando's routes that build throws, because `/metadata` conflicts with `/:id`, and Hono falls back to `TrieRouter`. The Wizer snapshot is taken after the module's top level and before any request, so every request repeats the build. StarlingMonkey runs it without a JIT. deno_core ran the same call in 3.7 ms.

## The change

`TrieRouter` inserts each route when the app registers it. The routes are then part of the prepared snapshot, and a match only searches them. The documentation and the build agent now create Hono with `new Hono({ router: new TrieRouter() })`. The contract text says that work a library defers to its first call repeats on every request.

The runner and the Kernel did not change. The preparation step still runs no handler, and neither the Kernel nor the runner knows about Hono, as ADR-0017 requires.

## Result

Each cell is the HTTP p50 in ms, measured in one window with runners interleaved. `split` is the unchanged app, one session per runner. `TrieRouter` is the changed app, three sessions per runner, shown as the range of session p50s. Every case returned 0 errors. Status and body matched the unchanged app on 43 requests per runner covering every declared route, trailing slashes, unknown paths and an archive write read back.

| Case | StarlingMonkey, `split` | StarlingMonkey, `TrieRouter` | deno_core, `split` | deno_core, `TrieRouter` |
| --- | ---: | ---: | ---: | ---: |
| Read, 110 ms apart | 50.7 | 13.6 to 19.8 | 32.3 | 14.5 to 29.3 |
| Read, back to back | 31.5 | 5.0 to 5.3 | 10.7 | 9.0 to 9.7 |
| Write | 52.9 | 9.2 to 23.3 | 35.2 | 25.8 to 32.3 |
| Alternating, `patients` | 68.6 | 21.6 to 35.1 | 32.4 | 27.4 to 29.0 |
| Alternating, `dashboard` | 30.0 | 23.7 to 36.4 | 32.0 | 29.6 to 31.6 |

In this window JavaScript before the first action fell from 43 ms to 2.1 to 2.6 ms on StarlingMonkey. The 31.7 ms in the phase table comes from the earlier three-session run. `dashboard` builds no failing router, so it did not change. At the time, switching functions on StarlingMonkey took 13 to 21 ms to reload and link each component. The 110 ms spacing roughly doubles every phase on both runners compared with back-to-back requests, which points at CPU frequency and scheduling after idle on this machine. That explanation is an inference.

## Linux measurements

The first Linux comparison ran release builds from `6fc7f56f` in Docker Desktop's arm64 Linux VM. Kaminando used Hono 4.13.13 with `TrieRouter`. Three interleaved sessions per runner completed without errors. The driver timed a warm Kernel from the HTTP client. For cold samples, it waited for the idle worker to exit after the app had been prepared.

| Case | StarlingMonkey, ms | deno_core, ms |
| --- | ---: | ---: |
| Warm GET, 110 ms between requests (session p50) | 13.7 to 17.2 | 21.9 to 23.1 |
| Warm POST (session p50) | 19.3 to 21.9 | 26.4 to 31.4 |
| Alternating functions (session p50) | 28.6 to 31.5 | 22.5 to 24.1 |
| Cold GET (maximum across both routes) | 155.0 | 72.5 |

Warm GET and POST used 200 samples per session. The alternating case used 100 per session. Each cold route used 30 new workers per runner. The slowest paired warm ratio was 1.36. The Linux VM ran a 7.0.14 LinuxKit kernel on nine vCPUs. The native Ubuntu measurements below use a separate synthetic app.

The follow-up [keeps several components linked per worker](https://github.com/danibram/konae/pull/65). On that VM, alternating p50 fell from 37.6–38.6 ms to 17.3–17.6 ms in a separate comparison. Cold p50 went from 139.8–167.3 ms to 35.0–35.2 ms. Worker spawns reuse verified file descriptors and map native code and memory images from them. [IPC/4 removes `shutdown`](https://github.com/danibram/konae/pull/64), so each request ends with its Store.

The Functions runner workflow runs a synthetic Hono fixture on native Ubuntu 24.04 amd64 and arm64. It compares the two packaged runners on HTTP GET, POST and alternating function paths, checks every response against the expected SQLite count, and verifies that the worker retires before each cold sample. The workflow uploads the samples for [ADR-0017](../adr/0017-typescript-functions-and-wasm-runner.md).

### Native Ubuntu results

On Ubuntu 24.04 with kernel 7.0.0-1020-azure, each architecture completed 1,300 verified HTTP requests across five sessions per runner. The warm columns give the StarlingMonkey to deno_core p50 ratios. The alternating column uses the larger of the two route ratios.

| Architecture | Warm GET ratio | Warm POST ratio | Alternating ratio | StarlingMonkey cold max, ms |
| --- | ---: | ---: | ---: | ---: |
| amd64 | 0.436 | 0.539 | 0.449 | 16.75 |
| arm64 | 0.530 | 0.646 | 0.532 | 21.04 |

Both architectures met the 1.5× warm limit and the 250 ms cold limit. [CI run and sample artifacts](https://github.com/danibram/konae/actions/runs/46317943189)

## S3 recovery

The MinIO counts below describe the earlier recovery drill. With a fresh lease, a Function can now skip the head GET before a write. The recovery test checks that S3 accepted a conditional PUT against the previous head and that a replay creates no new WAL segment. See [how app reads check S3](../operate.md#writer-leases-in-s3). The Docker comparison with Next.js uses local storage throughout.

On the same Linux VM, the protected app sent eight S3 requests per successful POST before receipt prelookup and dispatch checks were consolidated. The MinIO run added about 7 ms to the POST p50. One GET was enough to verify a completed read response. MinIO was local to the VM. These timings describe the local MinIO endpoint.

After the optimization, the protected Functions drill observed three head GETs and two PUTs to commit a new POST. A retry with a confirmed idempotency receipt used one head GET and created no WAL segment. The recovery drill also checked interrupted commits and writer takeover. [S3 change and proof](https://github.com/danibram/konae/pull/67)

The [Linux driver](../../spikes/functions-performance/linux.py) compares packaged runners on a synthetic Hono app. Git history before v0.18.1 contains the macOS drivers, Linux VM aggregates and native Linux samples.

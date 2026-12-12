# Functions performance

The archived Konae and Next.js reference workload (`spikes/functions-next/README.md`, removed from the tree in v0.18.1) compared HTTP reads, writes and uploads against the same app and data, including one Wasm component shared across the same Function declarations.

The [Next.js comparison](functions-next-comparison.md) measures public and authenticated data operations, admission under load, and Files uploads on local storage on macOS.

The [comparison with 0.13.0](functions-release-comparison.md) repeats the reference on Linux and measures grouped writes against MinIO. It also compares preparation for separate and shared Function entries.

A warm StarlingMonkey request for a Kaminando read took 35 to 50 ms, against 11 to 29 ms on deno_core. Almost all of it was Hono rebuilding its router in every request. Building the router at the top level of the module removes that work. Each request still starts in a fresh instance and keeps durable state in SQLite.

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

On the same Linux VM, the protected app sent eight S3 requests per successful POST before receipt prelookup and dispatch checks were consolidated. The MinIO run added about 7 ms to the POST p50. One GET was enough to verify a completed read response. MinIO was local to the VM. These timings describe the local MinIO endpoint.

After the optimization, the protected Functions drill observed three head GETs and two PUTs to commit a new POST. A retry with a confirmed idempotency receipt used one head GET and created no WAL segment. The recovery drill also checked interrupted commits and writer takeover. [S3 change and proof](https://github.com/danibram/konae/pull/67)

The macOS drivers, Linux VM aggregates and native Linux samples were archived in git history under `spikes/functions-performance/` before the v0.18.1 cleanup.

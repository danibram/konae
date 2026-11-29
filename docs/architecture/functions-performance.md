# Functions performance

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

The runner and the Kernel did not change. The preparation step still runs no handler, and neither the Kernel nor the runner knows about Hono, as ADR-0018 requires.

## Result

Each cell is the HTTP p50 in ms, measured in one window with runners interleaved. `split` is the unchanged app, one session per runner. `TrieRouter` is the changed app, three sessions per runner, shown as the range of session p50s. Every case returned 0 errors. Status and body matched the unchanged app on 43 requests per runner covering every declared route, trailing slashes, unknown paths and an archive write read back.

| Case | StarlingMonkey, `split` | StarlingMonkey, `TrieRouter` | deno_core, `split` | deno_core, `TrieRouter` |
| --- | ---: | ---: | ---: | ---: |
| Read, 110 ms apart | 50.7 | 13.6 to 19.8 | 32.3 | 14.5 to 29.3 |
| Read, back to back | 31.5 | 5.0 to 5.3 | 10.7 | 9.0 to 9.7 |
| Write | 52.9 | 9.2 to 23.3 | 35.2 | 25.8 to 32.3 |
| Alternating, `patients` | 68.6 | 21.6 to 35.1 | 32.4 | 27.4 to 29.0 |
| Alternating, `dashboard` | 30.0 | 23.7 to 36.4 | 32.0 | 29.6 to 31.6 |

In this window JavaScript before the first action fell from 43 ms to 2.1 to 2.6 ms on StarlingMonkey. The 31.7 ms in the phase table comes from the earlier three-session run. `dashboard` builds no failing router, so it did not change. Alternating requests on StarlingMonkey still pay the function switch described below. The 110 ms spacing roughly doubles every phase on both runners compared with back-to-back requests, which points at CPU frequency and scheduling after idle on this machine. That explanation is an inference.

## What remains

- A StarlingMonkey worker holds one linked component. A request for another function of the same version drops it, reads the 50.9 MB native file, deserializes it and links it again. That switch took 13 to 21 ms and is now most of an alternating request. The Kernel's slot choice does not look at which function a worker holds, and a sequential client never opens the second slot.
- Every number here comes from macOS. Linux sets `memory_init_cow(false)` because workers run with a zero file-size limit, so its instantiate cost is unmeasured.
- Protected apps confirm each commit in S3 and verify the head around it. Those round trips are unmeasured.
- The retained Store for the `shutdown` hook keeps the last request's realm alive until the next request or retirement.

The instrumentation patch, the drivers and the per-sample results are in [spikes/functions-performance](../../spikes/functions-performance/README.md).

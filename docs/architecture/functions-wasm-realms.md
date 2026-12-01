# One StarlingMonkey realm per function

The pinned embedding needs an engine patch. The prototype evaluated a Hono bundle, a zod bundle and a third function in separate realms in one Wizer snapshot. The Kernel dispatched Hono and zod by IPC/3 name. The HTTP check also reached all 30 named functions in the larger fixture. The app folder still carries the published ESM so the destination can prepare it from the same bytes.

Keep per-function components as the default. The 30-function run reached 372.22 ms cold under higher host load, above the 250 ms limit. The worst paired warm GET p95 was 1.56x deno_core in that run. The report's p95 ratios describe the historical experiment. [ADR-0020](../adr/0020-wasm-functions-runner.md) uses warm p50 on native Linux for the production comparison.

The current Kernel uses IPC/4 and the stock StarlingMonkey runner. It can reuse a native component when several Functions name the same ESM entry, and the runner creates a fresh Store for each request. The [shared-component fixture](../../spikes/functions-shared-component/README.md) measured that layout with explicit route dispatch. The [Linux reference](../../spikes/functions-next/results/reference-linux-arm64.md#linux-arm64-reference) recorded one cache object instead of four, with a higher rebuild cost after editing one entry. The stock layout evaluates the shared entry in a single JavaScript realm. Separate module initialization for each bundle inside one component remains specific to the prototype below.

## What the patch does

ComponentizeJS 0.21.0 pins StarlingMonkey at `9dda8ba7` and the engine pins SpiderMonkey at `FIREFOX_147_0_4_RELEASE_STARLING`. The npm release ships the engine with SHA-256 `b45eb4dda2fed0eaecd4e5581fb26a99e642d001dbf82f3698aba27564a78ea1`. A Wizer 10.0.0 probe built with that engine returned `undefined` for `typeof ShadowRealm`. StarlingMonkey creates a content global and an internal binding initializer global. Its embedding exposes no API to create a content realm for another bundle. [Pinned engine source](https://github.com/bytecodealliance/StarlingMonkey/blob/9dda8ba7fcda2e17c6795d402f0478cf4c1f7f37/runtime/engine.cpp)

The [prototype patch](../../spikes/functions-wasm-realms/prototype.diff) includes the embedding changes. They create a global and initialize standard classes for each bundle. The engine compiles and evaluates self-contained ESM in each realm during preparation and leaves import resolution for those modules closed. The realms share the coordinator's SpiderMonkey compartment and have separate globals and JavaScript intrinsics. Each realm gets its own Web API polyfills. The builder minifies each guest module after adding the adapter. The coordinator holds the named handlers and exposes the existing WIT exports and four host imports. The worker instantiates a fresh Store for each invocation.

The `realm-per-function` Cargo feature adds `--prepare-realms` and a cache-only launch path for the experiment. The launcher binds to one app version in a single-app development Kernel. It supplies a private cache, the app version scope and the patched engine digest. The cache key includes that scope, the sorted bundle map and the builder fingerprint. The Kernel still leases workers by Deployment and artifact version. IPC/3 carries the bundle map and selected name as before. A production launcher needs the app version identity from the Kernel rather than a manually assigned experiment scope.

The optimized engine SHA-256 was `bab74df5076d53b349be11d240dd0f07c1278ad73d07228c083aefd553b1a10a`. CMake configuration took 79.27 s, including dependency fetches. The successful build retry took 291.18 s with three build jobs. It reused some objects from the failed attempts and rebuilt OpenSSL and the final Wasm. Building the local cbindgen 0.29.0 binary took 235 s. No part of the engine build is included in the app preparation costs.

## Isolation through the Kernel

I used `konae dev` with the patched worker, the stock IPC/3 Kernel and a prepared cache. The Hono and zod requests ran in the same worker PID before and after the warm run. The fixture issued these requests in order.

| Request | HTTP status | Body |
| --- | ---: | --- |
| `GET /api/a` | 200 | `{"init":[1,1],"before":[1,1],"after":[2,2],"n":909}` |
| `GET /api/b` | 200 | `{"init":[null,null],"seen":[null,null],"n":7}` |
| `GET /api/a` again | 200 | `{"init":[1,1],"before":[1,1],"after":[2,2],"n":909}` |
| `GET /api/b` again | 200 | `{"init":[null,null],"seen":[null,null],"n":7}` |
| Final `POST /api/a` with `{"amount":1}` and a fresh idempotency key | 200 | `{"init":[1,1],"before":[1,1],"after":[2,2],"n":969}` |
| `GET /api/a?refuse=yes` | 403 | `{"error":"The function cannot invoke this Server Action.","code":"function.action-not-allowed"}` |
| `GET /api/b?refuse=yes` | 403 | `{"error":"The function cannot invoke this Server Action.","code":"function.action-not-allowed"}` |

The pairs hold `globalThis.realmProbe` and `Array.prototype.realmProbe`, in that order. A sets both to 1 at module initialization and increments both inside its handler. B records both at module initialization and on every call. A can read and increment the counter. B can read its own query, which returns 7. Each refusal attempts the other function's query. The Kernel applies the allowlist for the name in Invoke, and its existing refusal takes precedence over the handler's reply.

## Costs on the same Mac

I ran both layouts on an 11-core Apple M3 Pro with macOS 26.6.1, ComponentizeJS 0.21.0, Wizer 10.0.0 and Wasmtime 38.0.4. Each app had the same Hono 4.13.13 bundle. The larger apps added the same zod 4.6.7 bundle and distinct trivial functions. I verified that a function's published ESM bytes matched across fixture sizes. The preparation script timed serial, fresh-cache builds through native precompilation. It summed the individual builds for each per-function entry. Each app-wide component used a separate empty cache. The table uses one sample for each component and records actual file lengths.

| Functions | Per-function prepare, s | Realms prepare, s | Per-function portable bytes | Realms portable bytes | Per-function native bytes | Realms native bytes |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 3.57 | 3.34 | 13,734,138 | 15,929,250 | 49,962,664 | 51,830,984 |
| 3 | 10.31 | 3.90 | 47,273,319 | 27,422,744 | 157,309,944 | 65,741,000 |
| 10 | 32.16 | 3.85 | 141,218,797 | 35,165,064 | 507,048,592 | 74,129,608 |
| 30 | 136.26 | 8.07 | 409,634,178 | 56,967,404 | 1,506,301,872 | 95,101,128 |

The 30-function case took 14% of the portable bytes and 6.3% of the native bytes of 30 separate components. With one function the realm build consumed more native bytes. The preparation times measure a clean build of every bundle under variable load on the shared Mac. The earlier per-function run measured 102.63 s for all 30 bundles. They occupied the same number of native bytes. A release changing one bundle would pay for only that bundle in a per-function cache that can reuse unchanged inputs.

For HTTP I alternated five restarts per layout on the three-function fixture around 18:07 and the 30-function fixture around 18:18 local time. The Kernel used the same debug binary and optimized workers. The first GET starts the worker with a prepared native artifact. Filesystem cache state is uncontrolled. Each restart uses one HTTP connection. The three-function fixture makes 60 warm authenticated Hono GETs and 60 Hono POSTs. The larger fixture makes 50 of each so the additional route checks fit the Kernel rate limit. GET reads SQLite. POST parses a small JSON body, increments SQLite, reads the result and commits a receipt. Every response and increment matched. The five starts per layout each returned the two expected allowlist refusals. The deno_core runner uses a V8 startup snapshot from the existing B1 release build.

| Functions | Layout | Cold GET median / max, ms | Warm GET p50 / p95, ms | Warm POST p50 / p95, ms | Worker RSS cold / warm, MiB |
| ---: | --- | ---: | ---: | ---: | ---: |
| 3 | One component with realms | 110.88 / 240.26 | 9.29 / 15.72 | 12.44 / 20.10 | 18.30 / 20.42 |
| 3 | One component per function | 143.39 / 288.16 | 4.33 / 5.79 | 6.53 / 7.97 | 21.41 / 28.09 |
| 3 | deno_core with snapshot | 145.82 / 188.37 | 15.67 / 28.33 | 19.03 / 34.91 | 21.92 / 37.14 |
| 30 | One component with realms | 244.02 / 372.22 | 16.61 / 21.24 | 22.73 / 31.98 | 21.62 / 24.05 |
| 30 | One component per function | 215.71 / 260.32 | 13.52 / 20.52 | 19.52 / 29.34 | 106.09 / 112.53 |
| 30 | deno_core with snapshot | 137.59 / 205.79 | 17.73 / 28.68 | 22.81 / 35.41 | 22.09 / 37.84 |

The warm columns are medians of the five run percentiles. In the three-function realm runs, GET p50 ranged from 4.89 to 12.50 ms and GET p95 from 5.85 to 25.36 ms. POST p50 ranged from 6.69 to 17.05 ms and POST p95 from 8.23 to 44.89 ms. The largest paired realm-to-deno_core ratio was 1.10x for POST p95. RSS is the worker process from `ps` after the first GET and the warm series. It includes shared pages and excludes the Kernel and preparation processes. The wall measurements cover scheduling, IPC, Wasm and SQLite together.

The 30-function realm runs had cold GETs from 162.72 to 372.22 ms at one-minute host load from 22.9 to 40.5. Their median p95 ratios were 0.74x for GET and 0.90x for POST. The worst paired p95 ratios rose to 1.56x and 1.51x. An earlier five-round 30-function comparison with deno_core had a 239.10 ms maximum cold GET and a worst paired warm ratio of 1.10x. The stock runner on this branch links every per-function component at Init. A per-function runner that loads only the named component would have a different cost.

An earlier 30-function development build with the unminified adapter prepared successfully. It declared 1,169 Wasm memory pages, or 73.06 MiB, and the first HTTP request returned 502 `worker_memory_limit`. The minified build declared 833 pages, or 52.06 MiB, and served requests under the same 64 MiB limit. I measured the page counts with `wasm-tools print`. Exploratory cold requests on the minified component took 425.19 and 607.14 ms after preparation. Keep headroom and reproduce the cold guard under load before switching the default.

## Risks before production

- Source inspection shows one SpiderMonkey runtime, one job queue and one rejection tracker. A function can stall snapshot preparation or spend time running jobs in the same Store. The destination must reject unresolved or disallowed initialization before admitting a version. The prototype does not enforce the production initialization contract.
- The coordinator handles raw module namespaces, functions and promises from the child realms. Per-realm JavaScript classes and clean test results do not establish a security boundary for these values. Define and test the bridge before exposing the combined layout to real apps. Keep the Kernel's action allowlist authoritative.
- SpiderMonkey's seed source and the Store's captured random state need parity tests. This experiment did not measure random sequences, `Date()` or implicit `new Date()`.
- The realms share Wasmtime's linear memory limit and the worker RSS budget. A large snapshot charges every invocation. Measure large bundles, body and response limits, garbage collection and retained worker RSS before choosing a production cap.
- The prototype uses polyfills for Request, Response, URLs, text codecs and streams. It does not establish parity for Web APIs, large bodies, cancellation or shutdown. The timings include the polyfills and do not isolate the cost of realm dispatch.
- Keep a separate component, engine and worker pool for each app version. A version switch must retire the old generation and leave its cache entry pinned until its last worker exits.

## Reproduce the experiment

The prototype targets the IPC/3 runner at `4d3d8563` on `origin/functions/wasm`. Its worker protocol and host interface differ from the current ones. From the repository root, apply the prototype in a checkout of the original revision.

```sh
patch="$(pwd)/spikes/functions-wasm-realms/prototype.diff"
git fetch origin functions/wasm
git worktree add --detach /tmp/konae-wasm-realms-ipc3 4d3d8563
git -C /tmp/konae-wasm-realms-ipc3 apply "$patch"
cd /tmp/konae-wasm-realms-ipc3/kernel-rs/functions-runner-wasm
```

Use the existing ComponentizeJS tools and Wasmtime CLI. Run `measure/realms/build-engine.sh` from the runner crate with the existing WASI SDK 30, the local cbindgen 0.29.0 binary and a private empty work directory. Export the resulting path in `KONAE_STARLING_REALM_ENGINE` and its SHA-256 in `KONAE_STARLING_REALM_ENGINE_SHA256`. Install the crate's pinned guest dependencies with `npm ci` and build the runner with `cargo build --release --locked --features realm-per-function`.

Run `python3 measure/realms/fixture.py <work>/fixture-<count> <count>` for 1, 3, 10 and 30. Run `python3 measure/realms/prepare.py <work> <runner>` with `KONAE_STARLING_TOOLS`, `KONAE_STARLING_NODE` and `KONAE_STARLING_WASMTIME` set. It writes JSON Lines and removes the temporary cache after each build.

For HTTP, let `konae dev` write its development ESM once and stop the Kernel. It emits unminified bundles. Build the baseline from those `server/*.mjs` files with `--prepare` and `measure/starling-component.sh`. Build the app-wide component with `--prepare-realms`, using the exact development ESM in a JSON object keyed by declared function name and `measure/realms/component.sh` as builder. Set `KONAE_STARLING_REALM_APP_VERSION` to a unique scope for this app version. Use that scope, engine digest and private `KONAE_STARLING_CACHE` directory in the cache-only launcher. Run `python3 measure/realms/http-probe.py <app-folder> <launcher> <kernel-binary>`.

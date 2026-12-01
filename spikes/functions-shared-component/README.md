# One native Wasm component for several HTTP Functions

This experiment predates the [Konae and Next.js reference workload](../functions-next/README.md). Use that workload to compare the shared layout with the same read, write and upload cases.

This fixture compares two layouts using the same Kernel, preparer and StarlingMonkey runner. In the separate layout, each Function has its own ESM entry. In the shared layout, every Function names the same entry. That entry dispatches the fixture's exact HTTP paths to their handlers. Each named Function still declares its own access, methods and Server Actions.

The Kernel prepares one native component for identical ESM bytes. The runner opens the component once per worker and creates a fresh Store per invocation. The probe verifies each HTTP response, the final SQLite counters, the native object count, a sign-in requirement and refusals for actions outside the selected Function's allowlist. Each response also checks that mutations to the previous request's globals and prototypes have disappeared.

This fixture uses the stock engine and one dispatch module. The [earlier engine-patch experiment](../../docs/architecture/functions-wasm-realms.md) evaluated each bundle in its own realm during preparation. This fixture does not measure that layout, run cron jobs, or test application modules that change globals during initialization. Use it on loopback with synthetic data.

## Run

Supply release builds of all three binaries from the same revision. The script starts temporary Kernels, alternates the layout order and deletes the fixtures when it exits.

```sh
python3 spikes/functions-shared-component/run.py \
  --kernel /path/to/kernel \
  --runner /path/to/konae-functions-runner-wasm \
  --preparer /path/to/konae-functions-prepare \
  --functions 3 10 \
  --out /tmp/shared-component.json
```

The first boot runs with an empty native cache. Its time includes Kernel startup, preparation and health polling. The later boots reuse the same cache. In each session the driver verifies one anonymous refusal, one successful GET and one action refusal per route, then alternates GET and POST over a single HTTP connection. The JSON records timings by session, verified response counts and native component sizes. Use matching hardware and binaries to compare runs.

## macOS ARM64 result

The release binaries used for the Functions and Next.js comparison at `5ca0a234` completed 880 response checks across five sessions per layout and fixture size. Warm times below are medians of the five session p50s. Boot time is one empty-cache sample per layout.

| Named Functions | Layout | Native objects | Native MiB | First boot, s | Warm GET p50, ms | Warm POST p50, ms |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 3 | Separate | 3 | 139.7 | 42.7 | 3.52 | 4.25 |
| 3 | Shared | 1 | 46.6 | 14.7 | 2.72 | 3.76 |
| 10 | Separate | 10 | 465.8 | 140.5 | 4.08 | 3.98 |
| 10 | Shared | 1 | 46.6 | 13.9 | 2.74 | 3.94 |

The native storage reduction follows the object count. The ten-Function session GET p50s ranged from 3.99 to 4.18 ms with separate components and 2.61 to 3.23 ms with a shared component. The median session GET p95 was about 129 ms for both layouts, with only 15 timed GETs in each session. Repeat on Linux with app bundles and more samples before drawing conclusions about tail latency or changing the default runner layout.

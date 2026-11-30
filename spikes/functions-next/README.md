# Reference workload for Konae and Next.js

The benchmark runs the same Hono handlers in Konae Functions and a production Next.js Route Handler. [workload.json](./workload.json) names the scenario version, seed sizes and load profiles. Keep that contract fixed when comparing Kernel changes.

| Scenario | Work verified |
| --- | --- |
| Public and authenticated reads | The same 20 ordered rows per response. Authenticated reads select rows for the signed-in actor. |
| Public and authenticated writes | Identical deterministic IDs and payloads. Both servers commit the row and its idempotency receipt. The probe checks replay, conflict and authentication refusals. |
| Public and authenticated byte ingress | Both handlers receive the same bytes and return their size and SHA-256. The bytes are discarded. |
| Authenticated file upload | Both servers reserve an upload, receive and hash the bytes, and persist the file before responding. The benchmark reads the stored bytes back and checks SHA-256. |
| Anonymous file upload attempt | Both servers refuse persistent storage without a session. Denial latencies are reported separately. |
| Three parallel authenticated reads | The timer ends when the last of the three verified reads has returned. |

The driver creates 48 synthetic accounts, copies their identity database to Next.js and gives both servers the same SQLite rows. It alternates server order and checks every timed operation. It verifies database and file state before deleting the fixture. The native Konae Files endpoint and the Next.js SQLite and filesystem adapter have different metadata implementations. The file case compares their user-visible work and durability. Both servers bind to loopback. The Kernel runs with its development worker policy, including in the Linux VM.

## Run

Use Python 3, Bun, Node.js 26.0.0 and matching release builds of the Kernel, Wasm runner and preparer. The script builds Next.js with its lockfile. You can also reuse a Next.js build from the same source with `--next-build`.

```sh
python3 spikes/functions-next/run.py \
  --kernel /path/to/kernel \
  --runner /path/to/konae-functions-runner-wasm \
  --preparer /path/to/konae-functions-prepare \
  --out /tmp/functions-reference.json
python3 spikes/functions-next/summarize.py /tmp/functions-reference.json
```

Use `--profile smoke` for a quick run, `--profile tuned` for record operations at concurrency 24, and `--profile trace` to match public-read samples at concurrency 8 to local Kernel spans. The `trace-warm` profile sends a parallel warmup before those same timed reads. Use `--worker-slots` to vary the number of slots while keeping the workload fixed. The trace profiles measure diagnostic overhead separately. The default reference runs five paired rounds. The report records the scenario ID, binary digests, native component sizes, timings and validation counts.

Use `--layout shared` to reuse one component across the same four named Functions. The Functions retain their access and action declarations. The shared entry dispatches by the fixture paths with the stock StarlingMonkey engine. Use `--reprepare` in both layouts to change one Function entry and repeat startup with the original native cache. This measures startup and preparation after a source change.

To inspect or run the apps separately, generate the editable Konae folder with `python3 spikes/functions-next/run.py --emit-app /tmp/reference-app`. The Next.js source is under [next/](./next). Copy [records.mjs](./records.mjs) into the Next.js folder before building it.

See the [measured Linux ARM64 reference](./results/reference-linux-arm64.md). The earlier JSON reports in [results/](./results) use a different workload with a Next.js-only anonymous storage case. Compare runs with the same scenario ID and profile.

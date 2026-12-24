# k6 load tests against Next.js and other servers

These tests send the same requests to Konae Functions, Next.js, plain Node, Bun, Deno and workerd, and check every reply. For each task they report correct replies per second, latency, CPU per reply and memory.

Every server runs the handlers in `app/handlers.mjs` against the same SQLite rows, sessions and idempotency receipts. The Konae sides run the real Kernel with its admission limits, authentication, Usage records and isolated workers. [Functions engines](../../../docs/architecture/functions-engines.md) has the results and what they mean.

## Run them

You need Docker with at least nine CPUs. The servers use CPUs 0 to 5 and k6 uses CPUs 6 to 8.

1. Build the Linux binaries of this checkout:

   ```sh
   load=spikes/functions-performance/load
   docker build -f $load/Dockerfile.binaries --target base --output type=local,dest=/tmp/konae-bin .
   docker build -f $load/Dockerfile.binaries --target v8 --output type=local,dest=/tmp/konae-bin .
   ```

2. Run a short comparison:

   ```sh
   bash $load/run.sh /tmp/konae-bin /tmp/konae-results \
     --sides next,konae-wasm,konae-v8 --tasks get-anonymous,post-authenticated
   ```

3. Read the printed table, or the raw rows in `/tmp/konae-results/runs.jsonl`.

4. Compare the sides. Use at least three rounds:

   ```sh
   python3 $load/summary.py /tmp/konae-results
   ```

`run.sh` passes every other option to `bench.py`. Run it with `--help` to list them.

## Tasks

| Task | What it does |
| --- | --- |
| `hello` | Returns a fixed JSON message |
| `get-anonymous` | Reads 20 rows without a session |
| `get-authenticated` | Checks the session and reads 20 rows of that user |
| `post-anonymous` | Validates JSON, inserts a row and stores a receipt |
| `post-authenticated` | The same with a session |
| `wide` | Reads 200 rows |
| `steps` | Makes three queries in one request |
| `compute` | CPU work in JavaScript, no rows |
| `order` | Parses an order of 60 lines, groups and adds them |
| `unauthorized` | Refuses a request without a session |
| `mixed` | Eight reads for every two writes, half of each with a session |

## Sides

`next`, `node`, `bun`, `deno` and `workerd` start one server process per app, which is how those apps would be deployed on one machine. workerd runs only the tasks without rows, because it has no SQLite access from a plain worker.

A Konae side starts one Kernel for all the apps. `konae-wasm`, `konae-deno` and `konae-v8` pick the runner. `konae-v8-frozen` sets `KONAE_FUNCTIONS_V8_REALM=frozen`.

Add `+NAME=value` to a Konae side to change its environment, and `+KERNEL=path` to run another Kernel binary. This compares two builds in the same run:

```sh
--sides konae-v8,konae-v8+KERNEL=/bench/kernel-before
```

## What makes a result count

- k6 compares each body with the expected one, byte for byte. Only correct replies count in the rate and the latency.
- After each trial with writes, the test counts the new rows in SQLite. They must match the 201 replies.
- CPU comes from `/proc`, for the server and all its children, during the trial. It does not include k6.
- Memory is the proportional set size, so pages that processes share count once.
- Before and after each trial, `bench.py` times a fixed piece of work on the server CPUs. It repeats a trial once when other programs slowed that work by more than 20%, and writes the ratio in `slowness`.
- The order of the sides rotates in each round.
- `summary.py` divides each side by the reference only in rounds where `slowness` was within 10% for both, and takes the median. It widens the limit to 25% when no round qualifies. Rates and latencies are medians of the trials with `slowness` up to 1.3.

The Kernel limits each account to 120 requests every ten seconds. The default of 160 accounts per app allows about 11,000 authenticated requests per second in total. k6 also sends a different `X-Forwarded-For` address in each request, so the limits per client do not apply.

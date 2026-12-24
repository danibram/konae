# Functions engines

Konae runs each Function request in a fresh JavaScript state inside an isolated process. This page is the record of a comparison made on 24 December 2026, between 0.29.1 and 0.30.0. It measures that design against Next.js and other servers, and says why StarlingMonkey stays the engine of Konae Functions.

With StarlingMonkey, Konae answered 0.46 to 0.83 times as many requests per second as Next.js on the same CPUs, with about an eighth of the memory in every task except a flood of refused requests. An experimental V8 runner reached 0.72 to 1.10 times when it kept one frozen JavaScript realm between requests. The Functions contract does not allow that.

The V8 runner, the test harness and the raw results are not in `main`. They are in the branch [`archive/functions-v8-runner`](https://github.com/danibram/konae/tree/178cde795568d86401d8dda3ebafcb0fcb2c383e/).

## Compared with Next.js under k6

We ran the tests on 24 December 2026 in Docker on a Mac with an Intel Core i9-9980HK. The servers had six CPUs and k6 had three. Six apps ran at the same time with four clients each. Next.js 16.5.3 on Node 26 ran as one process per app, and one Kernel served all six Konae apps with two workers each. Every server ran the same handlers against the same SQLite rows, sessions and idempotency receipts, with the same SQLite durability.

Other programs used the Mac during the tests. Before and after each trial the harness times a fixed piece of work. Each factor is the median over the rounds in which that work took the same time for both sides, within 10%, or 25% for one cell. Single rounds still differ by up to 20%, so read a difference below 0.15 as noise. An earlier run that day, with mimalloc in the Kernel, gave factors within 0.17 of these on the reads and the compute tasks. The [raw rows](https://github.com/danibram/konae/tree/178cde795568d86401d8dda3ebafcb0fcb2c383e/spikes/functions-performance/load/results/2026-12-24) are in the archive. The absolute numbers are medians of the 372 of 489 trials that other programs slowed the least. k6 checked 4.2 million replies and found 14 wrong, all from deno_core when it ran out of time.

Correct replies per second. The factor compares each side with Next.js in the same round.

| Task | Next.js | Konae, StarlingMonkey | Konae, V8, new context | Konae, V8, frozen realm |
| --- | ---: | ---: | ---: | ---: |
| Fixed message | 3,064 | 2,454 (0.83×) | 1,858 (0.55×) | 3,385 (1.10×) |
| GET, 20 rows, no session | 3,261 | 2,033 (0.66×) | 1,458 (0.45×) | 2,612 (0.81×) |
| GET, 20 rows, session | 2,894 | 1,917 (0.60×) | 1,374 (0.46×) | 2,628 (0.86×) |
| POST, no session | 2,132 | 1,390 (0.64×) | 1,176 (0.54×) | 1,944 (0.82×) |
| POST, session | 2,177 | 1,348 (0.65×) | 1,160 (0.64×) | 1,616 (0.72×) |
| Eight GETs per two POSTs | 3,075 | 1,885 (0.62×) | 1,469 (0.42×) | 2,743 (0.91×) |
| GET, 200 rows | 2,569 | 1,379 (0.52×) | 1,311 (0.52×) | 2,020 (0.72×) |
| Three queries | 3,546 | 1,904 (0.49×) | 1,596 (0.48×) | 2,889 (0.77×) |
| CPU work in JavaScript | 2,597 | 1,102 (0.46×) | 784 (0.31×) | 2,223 (1.04×) |
| Order of 60 lines | 3,030 | 1,544 (0.56×) | 1,372 (0.49×) | 2,911 (1.02×) |
| Refused, no session | 4,173 | 12,843 (3.26×) | 12,906 (3.31×) | 12,361 (2.93×) |

With every CPU busy, StarlingMonkey reaches 0.46 to 0.83 times the rate of Next.js. The frozen realm reaches 0.72 to 1.10 times. It is level with Next.js on the fixed message, the mix of reads and writes, the order and the CPU work. It reaches 0.81 to 0.86 times on reads of 20 rows, and less on writes, large reads and three queries in one request. deno_core reaches 0.07 to 0.11 times with the development policy.

V8 with a new context per request reaches 0.31 to 0.64 times, less than StarlingMonkey. A profile on the same processor puts 47% of the worker's CPU in the creation of the context from its snapshot.

The limit is the CPU of the servers. Reads and compute kept 5.6 to 6 of the six CPUs busy on every side, and k6 used at most two of its three. On writes every side also waits for the disk. Next.js used 5.1 to 5.5 CPUs there and the frozen realm 4.4 to 5.

Konae answers a request without a session at least three times as fast as Next.js, because the Kernel refuses it before any JavaScript runs. k6 used all of its CPUs in that task.

Node, Bun, Deno and workerd without a framework served the fixed message 3.6 to 4.1 times as fast as Next.js. k6 used all of its three CPUs there, so they can go faster. They keep the module and the realm between requests.

With one app and eight clients, Next.js answered 971 anonymous reads per second, StarlingMonkey 929 and the frozen realm 1,546. One Next.js process runs JavaScript on one thread, and Konae has two workers for the app. On anonymous writes Next.js answered 803, StarlingMonkey 393 and the frozen realm 538. With two workers per app, the Kernel sends the writes of an app to one worker at a time. In a separate test, four workers per app (`KONAE_FUNCTIONS_APP_SLOTS=4`) let two of them write, and raised StarlingMonkey from 484 to 822 writes per second and the frozen realm from 790 to 1,210.

Eight clients is the number of requests that the Kernel admits per app. With 24 clients on one app it refused 89% to 96% of the requests, while Next.js made them wait and refused none. The test sends another request right after a refusal, which raises that share.

### At a fixed rate

At 900 requests per second over six apps, a third or more of the capacity of Next.js, the median reply of Konae takes 1 to 3 ms longer. Next.js has the higher p99 on reads. On writes the p99 changes too much between rounds to compare the engines. Over six rounds it moved between 17 and 153 ms for Next.js and between 30 and 258 ms for StarlingMonkey. The table gives p50 / p99 in ms.

| Task | Next.js | Konae, StarlingMonkey | Konae, V8, new context | Konae, V8, frozen realm |
| --- | ---: | ---: | ---: | ---: |
| GET, 20 rows, session | 2.2 / 29 | 3.5 / 6 | 3.3 / 8 | 2.8 / 6 |
| POST, session | 2.1 / 20 | 5.0 / 63 | 5.3 / 199 | 3.8 / 111 |

StarlingMonkey refused up to 8% of these writes with `503 queue_full`, and the V8 runner up to 17%. The Kernel admits eight requests per app and refuses the ninth at once, so a short pause becomes refusals. What causes the pauses is not known. Four workers per app instead of two did not lower the refusals. In a second test, `KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION=32` cut the refusals of StarlingMonkey from at most 1.4% to at most 0.1%. Next.js lets requests wait and refused none.

[The harness](https://github.com/danibram/konae/blob/178cde795568d86401d8dda3ebafcb0fcb2c383e/spikes/functions-performance/load/README.md) checks every body byte for byte and counts the rows that each trial leaves in SQLite.

## Where the CPU of a request goes

CPU time per reply in µs. For Konae the first number is the Kernel and the second is the worker.

| Task | Next.js | Konae, StarlingMonkey | Konae, V8, new context | Konae, V8, frozen realm |
| --- | ---: | ---: | ---: | ---: |
| Fixed message | 1,961 | 735 + 1,567 | 674 + 2,509 | 712 + 943 |
| GET, 20 rows, no session | 1,845 | 1,008 + 1,822 | 1,057 + 3,002 | 1,088 + 1,076 |
| GET, 20 rows, session | 2,067 | 1,179 + 1,843 | 1,239 + 3,037 | 1,158 + 1,001 |
| POST, session | 2,511 | 1,878 + 2,008 | 1,897 + 3,007 | 1,757 + 991 |
| GET, 200 rows | 2,332 | 1,635 + 2,619 | 1,612 + 2,873 | 1,648 + 1,190 |
| CPU work in JavaScript | 2,318 | 835 + 4,396 | 990 + 6,663 | 744 + 1,817 |

Memory is the proportional set size of the server and its children. The table leaves out the refused requests. Refusing 12,000 of them per second raised the memory of the Kernel to about 600 MiB in a test of 30 seconds. The Kernel before these changes did the same. We have not looked for the cause.

| Side | Idle, MiB | Under load, MiB | First reply of an app, ms |
| --- | ---: | ---: | ---: |
| Next.js, six processes | 348 | 1,017 to 1,450 | 6 |
| Konae, StarlingMonkey | 70 | 114 to 175 | 30 |
| Konae, V8, new context | 95 | 298 to 388 | 65 |
| Konae, V8, frozen realm | 151 | 444 to 521 | 133 |

## What changed in the Kernel

Two changes lower the cost of every request on every engine.

- The map of published apps holds shared references. Before, each request copied the whole Deployment record several times, with its Actions and Functions.
- The Kernel reads replies from the worker pipe itself. Before, a thread per worker read them and woke the request up. The Kernel still checks the memory of the worker every 5 ms while it waits and once more before it accepts the reply.

Together they raise the rate of StarlingMonkey by 9% to 18% depending on the task, and lower the CPU of the Kernel by 18% to 35%. Memory stays the same. That binary also held the V8 runner. [Pull request 158](https://github.com/danibram/konae/pull/158) has only the Kernel changes. Measured on five of these tasks, it answered 7% to 21% more requests with 27% to 39% less CPU of the Kernel.

We also tried mimalloc in the Kernel. In the one round where both trials were quiet it used 4% to 8% less CPU per request. It raised the memory of an idle Kernel with six apps from 70 to 105 MiB in every round. The Kernel keeps the C library allocator.

## Engines we tried

One worker answered the read of 20 rows without a Kernel. The table gives the CPU time per request on an Apple silicon laptop. The laptop was busy, so treat differences below a factor of two as noise.

| Engine and what a request gets | CPU per request | Keeps the contract |
| --- | ---: | --- |
| V8, a new context from a snapshot | 408 to 718 µs | Yes |
| V8, one frozen realm, module runs again | 162 to 187 µs | Not without a change to it |
| V8, one open realm, module runs again | 150 to 185 µs | No, a request can change `Array.prototype` for the next |
| V8, module and realm reused | 22 to 25 µs | No, this is how Workers and Node reuse state |
| QuickJS-ng, all memory restored from a copy | 230 to 325 µs | Yes |

A frozen realm that also shares Hono between requests took 37 to 39 µs. Hono keeps state in its own objects, so a request could then change the router of the next one. No Konae runner works that way.

We also looked at these projects.

- **Bun 1.5** has no documented isolation between requests in [`Bun.serve`](https://bun.com/docs/runtime/http/server), and one process per request costs far more than a context. It stays in Unkernel builds.
- **workerd** reuses an isolate between requests, and [its documentation](https://github.com/cloudflare/workerd) says that it is not a hardened sandbox. It would replace the V8 embedding, and Konae would still need its own process sandbox and its own fresh state.
- **Blood** is a systems language before its first stable release. It does not run JavaScript.
- **Ahead-of-time compilation of StarlingMonkey with weval** made the same read 2% slower in an earlier branch.

## The experimental V8 runner

[`kernel-rs/functions-runner-v8`](https://github.com/danibram/konae/tree/178cde795568d86401d8dda3ebafcb0fcb2c383e/kernel-rs/functions-runner-v8), in the archive, embeds V8 through the `v8` crate, without deno_core. It speaks the same private protocol as StarlingMonkey and the deno_core runner of that commit, shares their Web API code and passes their conformance cases.

By default it creates a new context for each request from a snapshot that already holds the Web APIs. It creates the next one right after a reply, so a request finds its context ready when the worker had time between two requests. Code of the app runs only in a context that serves one request.

With `KONAE_FUNCTIONS_V8_REALM=frozen` the worker keeps one realm. At the start it walks every object that code can reach from the globals and from the variables of the guest code, freezes it and records the globals. Each request runs the module again, so variables of the module start fresh. After the reply the runner deletes new globals and restores the old values. When it cannot restore them, it throws the realm away and creates another. It also throws the realm away when a request ends without a reply, because promise jobs of that request could still be waiting. If a module or a handler tries to change a frozen object, the worker runs that request again in a new context, and does the same for every later request of that Function. When the request had already called an Action or read its body, the worker answers with an error, so a mutation never runs twice.

Both modes run under a separate user, Landlock, seccomp, process limits and memory checks from the Kernel. A worker can start threads and no processes. It needs no delegated cgroup, which deno_core did. The host kernel must support Landlock.

### What the frozen realm gives up

A bug in the list of frozen objects would let one visitor's request affect another's. The tests write a mark on every object they can reach and look for it in the next request, but they cannot prove that V8 has no other channel. With a new context, V8 gives that separation itself.

Two independent reviews show the risk. The first found six defects that only the frozen realm had. In three of them a request reached the next one. The worst was a promise job of a failed request that ran during the next visitor's request, with that visitor's identity. The second found that a common npm package, `get-intrinsic`, read our replacement for a built-in property as a getter. A Function that used it answered 200 with wrong data. All of them are fixed and have a test.

With a new context the reviews found no way to read another request. They did find ways for one request to make a later one fail, for example by leaving most of the memory limit in use. Those are fixed too. The runner now collects garbage right after a heavy request and replaces the isolate when its memory stays high.

Code that patches built-in objects falls back to a new context per request, and so it does not get the speed. The runner learns of the change only from an error that the Function does not catch. If the app catches it, as Hono does to answer 500, every request to that Function keeps failing. The app must stop changing built-in objects, or the installation must use a new context per request.

## How other platforms isolate requests

| Platform | State between requests of the same version |
| --- | --- |
| Konae, StarlingMonkey and V8 `fresh` | None. Every request starts from the same snapshot |
| [Fastly Compute](https://www.fastly.com/documentation/guides/compute/developer-guides/sandbox-lifecycle/) | None by default. Reuse is opt-in |
| [Cloudflare Workers](https://developers.cloudflare.com/workers/reference/how-workers-works/) | Global variables stay in the isolate. The documentation advises against changing them |
| [Vercel Fluid compute](https://vercel.com/docs/fluid-compute) | Several requests can share one process at the same time, with its global state |
| [AWS Lambda](https://docs.aws.amazon.com/lambda/latest/dg/lambda-runtime-environment.html) | Objects declared outside the handler stay initialized |
| [Deno Deploy](https://docs.deno.com/deploy/reference/runtime/) | Instances are isolated from each other. The page does not say what stays between requests |

We cannot run Vercel, Workers, Lambda or Fastly on our hardware, so the table compares their documented model and not their speed. Next.js on Node stands for the reuse model in our tests, and workerd for the engine of Workers.

## Not measured

- Writes with synchronous S3 storage. The database was on a local disk, so writes here do not include the time of an object upload.
- The V8 runner on a production host. It ran in Docker with the default security profile.

## What we decided

- **StarlingMonkey stays the engine of Konae Functions.** Every request starts from an exact copy of prepared memory. V8 with a new context per request gives a similar separation, and it was slower than StarlingMonkey or level with it in every task.
- **The Kernel changes shipped in 0.30.0.** They keep the contract, the engine and the memory.
- **The V8 runner is archived.** Only its frozen realm comes close to Next.js, and that moves the separation between requests from the engine to a list of frozen objects that we would maintain. [ADR-0017](../adr/0017-typescript-functions-and-wasm-runner.md) would have to allow it first. The [README of the runner](https://github.com/danibram/konae/blob/178cde795568d86401d8dda3ebafcb0fcb2c383e/kernel-rs/functions-runner-v8/README.md) says how to work on it again.

## Ideas still open

- **Let requests of a busy app wait for a short time.** The Kernel refuses the ninth at once. An operator can raise `KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION` until then.
- **Lower the cost of the Kernel.** The Kernel alone uses between a third and three quarters of the CPU that Next.js uses for the whole request. No engine can go below that. The remaining cost is spread over wake-ups between the Kernel and the worker, SQLite, JSON checks and Usage records, without one large item.

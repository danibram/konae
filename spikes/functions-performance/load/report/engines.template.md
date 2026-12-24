# Functions engines

@@LEAD@@

## Compared with Next.js under k6

@@SETUP@@

@@TABLE@@

@@READING@@

[The harness](../../spikes/functions-performance/load/README.md) checks every body byte for byte and counts the rows that each trial leaves in SQLite.

## Where the CPU of a request goes

@@WHERE@@

## What changed in the Kernel

Two changes lower the cost of every request on every engine.

- The map of published apps holds shared references. Before, each request copied the whole Deployment record several times, with its Actions and Functions.
- The Kernel reads replies from the worker pipe itself. Before, a thread per worker read them and woke the request up. The Kernel still checks the memory of the worker every 5 ms while it waits and once more before it accepts the reply.

@@KERNEL@@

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

`kernel-rs/functions-runner-v8` embeds V8 through the `v8` crate, without deno_core. It speaks the same private protocol as the other two runners, shares their Web API code and passes their conformance cases.

By default it creates a new context for each request from a snapshot that already holds the Web APIs. It creates the next one right after a reply, so a request finds its context ready when the worker had time between two requests. Code of the app runs only in a context that serves one request.

With `KONAE_FUNCTIONS_V8_REALM=frozen` the worker keeps one realm. At the start it walks every object that code can reach from the globals and from the variables of the guest code, freezes it and records the globals. Each request runs the module again, so variables of the module start fresh. After the reply the runner deletes new globals and restores the old values. When it cannot restore them, it throws the realm away and creates another. It also throws the realm away when a request ends without a reply, because promise jobs of that request could still be waiting. If a module or a handler tries to change a frozen object, the worker runs that request again in a new context, and does the same for every later request of that Function. When the request had already called an Action or read its body, the worker answers with an error, so a mutation never runs twice.

Both modes run under a separate user, Landlock, seccomp, process limits and memory checks from the Kernel. A worker can start threads and no processes. It needs no delegated cgroup, which deno_core does. The host kernel must support Landlock.

### What the frozen realm gives up

A bug in the list of frozen objects would let one visitor's request affect another's. The tests write a mark on every object they can reach and look for it in the next request, but they cannot prove that V8 has no other channel. With a new context, V8 gives that separation itself.

Two independent reviews show the risk. The first found six defects that only the frozen realm had. In three of them a request reached the next one. The worst was a promise job of a failed request that ran during the next visitor's request, with that visitor's identity. The second found that a common npm package, `get-intrinsic`, read our replacement for a built-in property as a getter. A Function that used it answered 200 with wrong data. All of them are fixed and have a test.

With a new context the reviews found no way to read another request. They did find ways for one request to make a later one fail, for example by leaving most of the memory limit in use. Those are fixed too. The runner now collects garbage right after a heavy request and replaces the isolate when its memory stays high.

Code that patches built-in objects falls back to a new context per request, and so it does not get the speed. The runner learns of the change only from an error that the Function does not catch. If the app catches it, as Hono does to answer 500, every request to that Function keeps failing. The app must stop changing built-in objects, or the installation must use a new context per request.

## How other platforms isolate requests

| Platform | State between requests of the same version |
| --- | --- |
| Konae, StarlingMonkey, deno_core and V8 `fresh` | None. Every request starts from the same snapshot |
| [Fastly Compute](https://www.fastly.com/documentation/guides/compute/developer-guides/sandbox-lifecycle/) | None by default. Reuse is opt-in |
| [Cloudflare Workers](https://developers.cloudflare.com/workers/reference/how-workers-works/) | Global variables stay in the isolate. The documentation advises against changing them |
| [Vercel Fluid compute](https://vercel.com/docs/fluid-compute) | Several requests can share one process at the same time, with its global state |
| [AWS Lambda](https://docs.aws.amazon.com/lambda/latest/dg/lambda-runtime-environment.html) | Objects declared outside the handler stay initialized |
| [Deno Deploy](https://docs.deno.com/deploy/reference/runtime/) | Instances are isolated from each other. The page does not say what stays between requests |

We cannot run Vercel, Workers, Lambda or Fastly on our hardware, so the table compares their documented model and not their speed. Next.js on Node stands for the reuse model in our tests, and workerd for the engine of Workers.

## Not measured

- Writes with synchronous S3 storage. The database was on a local disk, so writes here do not include the time of an object upload.
- The V8 runner on a production host. It ran in Docker with the default security profile.

## Next options

@@NEXT@@

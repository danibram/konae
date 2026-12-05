# Build StarlingMonkey functions on the destination

Status: Accepted.

An app leaves Konae with the same sign-in and data rules. The editor and CLI both send ESM, including the dependencies each function needs. Startup on the destination must work with the released files even when the saved draft has changed. The owner selected StarlingMonkey as the production runner path on 2026-11-23.

## Decision

Keep the published `konae-functions/1` format. The app folder carries the declared ESM files in `server/` with their SHA-256 hashes and released metadata. The Kernel prepares the version with a pinned Rust helper before release, source import or serving an exported folder. The private runner protocol selects a function by name. Each distinct prepared bundle has its own snapshot. A worker can link several prepared components and creates a fresh instance for each request. The destination owns the component and native compilation cache. On a cache miss the request returns 503 and queues preparation outside its deadline.

When several Functions point to identical bundled ESM, the destination can reuse one prepared component. The Kernel still selects the declaration for the requested mount and checks its methods, access and Server Actions. On the shared-entry path, one handler dispatches the routes in a single JavaScript realm and every request starts in a fresh instance. [Declare Functions](../functions.md#declaration-rules) · [Shared-entry measurements](../../spikes/functions-shared-component/README.md)

The offline Gate checks the ESM artifact. For an online function change it also calls the same preparation check the Kernel runs on publish. Both report the same refusal code and sentence. Build diagnostics do not replace the refusal contract. Failed preparation leaves the prior release available.

The Kernel selects the Wasm launch policy by default. Operators can select deno_core with `KONAE_FUNCTIONS_RUNNER_KIND=deno`. Both policies run the same initialization check when the preparer is installed. The Ready handshake confirms the runner kind and requires `konae-functions-ipc/6`. Upgrade the Kernel, runner and preparer together. Wasm workers keep separate Linux identities, rlimits, RSS polling and deadline kill and reap. Docker's default security profiles apply. The Wasm path requires no cgroup delegation or privileged mounts.

Wasmtime maps precompiled components through read-only descriptors that the Kernel opens and verifies. Wasmtime reads mapped pages lazily and requires the backing file to stay unchanged while it is mapped. The Kernel replaces cache entries by rename so a worker can continue to use the verified file. The runner uses that file to initialize linear memory without a memfd under the worker's zero file-size limit. On macOS, the runner disables native unwind info to avoid the libunwind cost of unregistering a StarlingMonkey image.

## Consequences

The destination builds the snapshot and native code once for each prepared version. This adds work before serving a moved app and keeps the export small. Carrying a portable component would add an engine snapshot to each version and require a separate way to trust its relationship to the ESM. A separate Node build in each door would also split the preparation contract.

Separate entries allow the cache to reuse unaffected components when one handler changes. A shared entry needs one component for the group and any edit to it prepares that component again. The [realms experiment](../architecture/functions-wasm-realms.md) measured separate initialization within a single component on IPC/3 and recorded the remaining isolation and performance work.

On native Linux amd64 and arm64, require a StarlingMonkey HTTP p50 at most 1.5 times deno_core for warm GET, warm POST and alternating Hono routes. Compare the median of the session p50s for each case and route. Require every measured cold StarlingMonkey request after preparation to finish in under 250 ms. Use Docker's default security profiles for StarlingMonkey and the supported cgroup policy for deno_core. The Functions runner workflow records raw samples for both architectures. [Functions performance](../architecture/functions-performance.md)

The local Next.js comparison measures app-facing HTTP latency, completed throughput, and admission refusals. It uses the same Hono handler, session data, and local storage on each side. [Konae Functions and Next.js HTTP performance](../architecture/functions-next-comparison.md)

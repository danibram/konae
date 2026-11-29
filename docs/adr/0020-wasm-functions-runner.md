# Build StarlingMonkey functions on the destination

Status: Accepted.

An app leaves Konae with the same sign-in and data rules. The editor and CLI both send ESM, including the dependencies each function needs. Startup on the destination must work with the released files even when the saved draft has changed. The owner selected StarlingMonkey as the production runner path on 2026-11-23.

## Decision

Keep the published `konae-functions/1` format. The app folder carries the declared ESM files in `server/` with their SHA-256 hashes and released metadata. The Kernel prepares the version with a pinned Rust helper before release, source import or serving an exported folder. IPC/4 selects a function by name. Each bundle has its own snapshot. A worker can link several prepared components and creates a fresh instance for each request. The destination owns the component and native compilation cache. On a cache miss the request returns 503 and queues preparation outside its deadline.

The offline Gate checks the ESM artifact. For an online function change it also calls the same preparation check the Kernel runs on publish. Both report the same refusal code and sentence. Build diagnostics do not replace the refusal contract. Failed preparation leaves the prior release available.

The Kernel selects the Wasm launch policy by default. Operators can select deno_core with `KONAE_FUNCTIONS_RUNNER_KIND=deno`. Both policies run the same initialization check when the preparer is installed. IPC/4 Ready confirms the kind. Wasm workers keep separate Linux identities, rlimits, RSS polling and deadline kill and reap. Docker's default security profiles apply. The Wasm path requires no cgroup delegation or privileged mounts.

## Consequences

The destination builds the snapshot and native code once for each prepared version. This adds work before serving a moved app and keeps the export small. Carrying a portable component would add an engine snapshot to each version and require a separate way to trust its relationship to the ESM. A separate Node build in each door would also split the preparation contract.

On native Linux amd64 and arm64, require a StarlingMonkey HTTP p50 at most 1.5 times deno_core for warm GET, warm POST and alternating Hono routes. Compare the median of the session p50s for each case and route. Require every measured cold StarlingMonkey request after preparation to finish in under 250 ms. Use Docker's default security profiles for StarlingMonkey and the supported cgroup policy for deno_core. The Functions runner workflow records raw samples for both architectures. [Functions performance](../architecture/functions-performance.md)

The local Next.js comparison measures app-facing HTTP latency, completed throughput, and admission refusals. It uses the same Hono handler, session data, and local storage on each side. [Konae Functions and Next.js HTTP performance](../architecture/functions-next-comparison.md)

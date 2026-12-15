# TypeScript Functions load on demand behind a versioned runner contract

Status: accepted.

Declarative Server Actions cover most queries and mutations, but some apps need server-side TypeScript and npm packages without turning every installed app into a resident process. Functions run on demand in isolated child workers while the Kernel keeps ownership of authentication, SQLite, authorization, and durability.

## Decision

### Portable unit and module boundary

- Each Function is a TypeScript entry exporting `handle(request, context) -> Response` (frameworks such as Hono adapt via `app.fetch`). `app/functions.json` declares name, entry, mount, methods (`GET`/`POST`), access (authenticated by default), allowed Server Actions, and module `operations` (Files, Documents, OCR).
- The published `serverArtifact` uses ABI `konae-functions/1` and lives in `server/` inside the app folder with SHA-256 digests, separate from public `dist/`. The app folder carries portable ESM, accounts, data, and rules; engine snapshots and native caches are built on the destination and never imported as trusted state.
- Functions follow ADR-0015: when the `functions` module is off or idle, no worker runs. HTTP requests, [cron jobs](0011-the-kernel-runs-a-declared-schedule.md) with `scheduled` access, and File Intake consumers (SMTP, webhook, FTPS) can invoke Functions.

### Kernel services, transactions, and idempotency

- The Kernel authenticates the caller, fixes the app and actor, enforces `actions` and `operations` allowlists, and runs all SQLite queries and mutations inside the Kernel process. JavaScript never touches SQLite, the filesystem, raw network sockets, owner credentials, or MCP tools.
- Local (non-S3-protected) Function SQLite connections are pooled in separate read-only and read-write profiles; read-write connections are pooled only when no action in the app's `ActionProgram` references `changes()`, `total_changes()`, or `last_insert_rowid()`, preserving per-request counter parity.
- A `POST` Function with Actions requires `Idempotency-Key` and must consume the full request body before its first Action call. The Kernel opens the write transaction on the first Action and commits rows and the idempotency receipt (`v3:` fingerprint over method, path, canonical headers, byte length, and streaming SHA-256) together. Replays return `409 idempotency_replay` without replaying response bodies; lost post-commit confirmations return `409 mutation_outcome_unknown`. Files saves commit independently.

### Bounded streaming IPC and worker limits

- The Kernel and runners use `konae-functions-ipc/8`. The preparer still uses `konae-functions-wasm/1`. Operators upgrade all three together. The handshake rejects a version mismatch before the first invocation.
- A successful reply can carry its UTF-8 body verbatim. After the four-byte frame length, marker `0xfe` precedes a four-byte metadata length, JSON metadata and the body. The metadata includes the request capability, status, headers and body length in bytes. If escaping pushes metadata over 16 KiB, the runner uses the JSON envelope. The supervisor validates both formats against the same request and response limits. The `0xff` marker remains reserved for body and resource chunks.
- HTTP request bodies stream in 64 KiB binary frames up to 100,000,000 bytes (100 MB decimal, enforced on actual bytes, returning 413 above the limit), with an 8 MiB installation-wide pending-chunk budget. `Content-Length` POSTs signal EOF on the final data chunk. Each serialized Action call is capped at 1 MiB, 64 operations per request, 16 KiB response headers, and 1 MiB response body.
- Admission defaults to 64 requests per installation (`KONAE_FUNCTIONS_ADMISSION`) and 8 per Deployment (`KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION`), returning `503 queue_full` when full. Workers default to 8 per installation (`KONAE_FUNCTIONS_INSTANCES`) and 2 per Deployment (`KONAE_FUNCTIONS_APP_SLOTS`), with 64 MiB heap / 256 MiB RSS limits.
- Worker reservations queue in FIFO arrival order per Deployment. Mutating Functions with declared Actions are capped at `(app_slots / 2).clamp(1, 4)` concurrent worker slots per Deployment before reserving a worker, keeping worker headroom for concurrent reads while pipelining writes ahead of `write:{app}`.
- Every request runs in a fresh JavaScript state (Wasm Store or V8 realm) that is discarded immediately after the response is sent. There is no `shutdown` hook; retiring workers are killed and reaped by the supervisor.

### Engine-independent adapters and StarlingMonkey default

- Functions target a versioned Konae runtime contract independent of the JS engine. Engine-specific preparation, Web APIs, lifecycle, and containment live behind runtime adapters (`functions-runner-wasm` for StarlingMonkey, `functions-runner` for `deno_core`). Both runners must pass the same conformance suite without app code branching on the engine.
- **StarlingMonkey (Wasm)** is the default production runner. A pinned Rust preparer (`konae-functions-prepare`) snapshots each distinct ESM bundle with Wizer and compiles it with Wasmtime into a destination-owned cache; identical entries can share one prepared component while keeping per-request Store isolation. Workers run with separate Linux UID/GID, rlimits, RSS polling, and Docker's default security profiles without delegated cgroups.
- **`deno_core` (V8)** remains selectable via `KONAE_FUNCTIONS_RUNNER_KIND=deno` and requires a delegated Linux cgroup v2 subtree (`memory`, `pids`), Landlock, and seccomp.
- On native Linux amd64 and arm64, StarlingMonkey warm HTTP p50 must stay at most 1.5× `deno_core`, and cold start after preparation under 250 ms ([performance measurements](../architecture/functions-performance.md)).

## Rejected options

- **One resident Node/Deno server per app.** Scales memory with idle apps and breaks single-folder portability.
- **Exposing SQLite or filesystem access inside the worker/Wasm.** Breaks the sandbox boundary and splits authorization between the Gate and app code.
- **Reusing JS state across requests or keeping a `shutdown` hook.** Leaks per-request state/timers and holds instances open with no durable effect capability.
- **Shipping precompiled engine snapshots in app exports.** Ties exports to host architecture/engine versions and breaks trust boundaries.

## Consequences

- Moving an app folder between installations with different runners or architectures rebuilds the destination cache from portable ESM while preserving accounts, data, receipts, and rules.
- Work a framework defers to its first request (such as building a router lazily) repeats on every request; apps should initialize routes at module top level (e.g. Hono `TrieRouter`).
- Usage records per-function latency percentiles (up to 10,000 samples per app, no actor/body data).

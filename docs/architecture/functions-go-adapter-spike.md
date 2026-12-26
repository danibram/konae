# Go functions through the Konae contract

The spike asks whether the same app can use a Go or TypeScript handler and keep its accounts, rows and rules when it moves. The Go adapter uses the existing Wasm worker world and the Kernel's prepared-component path. The experiment requires the operator preparer in [the spike directory](../../spikes/go-functions/). It starts from `6f37a893` on `origin/functions/wasm-cache-and-proof`.

This report records the IPC/3 experiment. The IPC/4 Kernel at `957179ef` expects only `handle` and `spin` exports and requires component imports for WASI monotonic clock, polling and random. This fixture exports the IPC/3 shutdown hooks and provides its Preview 1 calls internally. The IPC/3 validator accepted the rebuilt Go component. The IPC/4 validator refused it with `function.wasm-import` before checking the exports. Reproduce the original experiment with the Kernel and runner from the pinned revision.

## Build

| Piece | Pin |
| --- | --- |
| Go | Go 1.27.4, darwin/arm64. Archive SHA-256 `91a44a2b8a716600ad94a4f143e156116620db8828086a6e3602291be9bd0bb4`. |
| Componentize Go | `v0.5.4` at `3498fa6b61333ed8dcceee139b3c6940d9fe6975`. The darwin/arm64 executable's SHA-256 is `b9c933f427aaa33a7ac090f209bda35ab2c60710f8ad1816d7524bb22cd70a53`. |
| WIT and bindings | `konae:worker/ipc` from the runner at `6f37a893`; file SHA-256 `6a62f1c17b037c970538f7dfdf1d937ec04590d55095bb7c1c941903151c4702`. Componentize Go pins `wit-bindgen-go 0.63.0` and `wit-component` / `wit-parser 0.262.0`. Go bindings use `go.bytecodealliance.org/pkg v0.4.1`. The world has no external WASI WIT dependency. |
| Fixture validation | `gopkg.in/validator.v2 v2.0.1` and Go's `encoding/json`. |
| Host and comparison tools | Wasmtime 38.0.4 in the runner, jco 1.42.0 for the local shim, ComponentizeJS 0.21.0 for TypeScript, Node 26.0.0, esbuild 0.25.12. |

The pinned Componentize Go README requires Go 1.27.1 or later. The build uses stock Go with `GOOS=wasip1 GOARCH=wasm` and a synchronous component world. It uses no WASI 0.3 async interface or patched Go runtime. Go's `wasip1/wasm` scheduler and collector here share one Wasm execution thread. That follows from the runtime target and engine configuration. The spike did not measure goroutine scaling. [Componentize Go v0.5.4](https://github.com/bytecodealliance/componentize-go/tree/v0.5.4), [Go 1.27.4](https://go.dev/doc/devel/release#go1.27.4).

The selected engine's existing runner compiles the portable component into local native code. The Kernel calls the preparer via `KONAE_FUNCTIONS_PREPARER`, checks SHA-256 and the component's imports and exports, and asks the runner to compile it. The Kernel opens the resulting native cache object read-only and sends the worker its descriptor in IPC/3 `InitPrepared`. It follows that sequence for both handlers. The spike preparer uses the runner's existing ComponentizeJS script for TypeScript. The Rust JavaScript preparer on the base branch is outside this comparison.

The upstream WASI HTTP example targets `wasi:http@0.3.0` and Wasmtime 49.0.3. The spike builds its HTTP adapter against Konae's WIT instead. [Componentize Go example](https://github.com/bytecodealliance/componentize-go/blob/v0.5.4/examples/wasip3/README.md).

The current manifest accepts JavaScript and TypeScript entries. The fixture has a valid ESM placeholder with a digest of the Go source, build inputs and WIT. The operator preparer recognizes that exact fixture and builds it from the spike directory. This is an operator test fixture. It does not add a Go entry to the product.

## WIT mapping

| Worker interface | Go mapping |
| --- | --- |
| `handle(input, limit)` | Decodes the admitted method, URL and headers into an `http.Request`. Calls an `http.Handler` in process. Returns status and headers in the worker reply envelope. |
| `op-worker-body-read` | Pulls the next request body chunk into an `io.Reader`. A POST parses the complete body before calling an action. |
| `op-worker-call` | A generic client marshals a named action and typed input. It decodes the result into an order or mutation result and checks the request context at the call boundary. The argument has no actor field. |
| `op-worker-response-chunk` | The response writer sends chunks up to 64 KiB and checks the reply and header limits. The worker buffers and validates the UTF-8 body. |
| `op-worker-failure` | Reports bounded failure codes. A native action refusal stays latched in the runner and retains the Kernel's status, code and message. |
| `now-ms`, `random-seed` | The embedded reactor shim uses these for the Go clock and seed. |
| `has-shutdown`, `shutdown`, `spin` | The fixture has no shutdown hook. It exports the contract's spin probe. |

The portable component's sole external import is `konae:worker/host`. The Go core module imports the Preview 1 calls below. The component satisfies them internally through [the shim](../../spikes/go-functions/preview1.wat), which uses the Go module's own linear memory. The runner registers no WASI environment.

| Go core imports | Backing |
| --- | --- |
| `args_sizes_get`, `args_get`, `environ_sizes_get`, `environ_get` | Empty argument and environment lists. |
| `clock_time_get` | Millisecond host wall time converted to nanoseconds. The monotonic ID uses a nondecreasing value local to the instance. Other IDs return `EINVAL`. This provides millisecond resolution and can stall if wall time moves backward. |
| `random_get` | Fills guest memory from successive 64-bit host seeds. |
| `fd_write` | Counts and discards stdout and stderr writes, including panic text. Other FDs return `EBADF`. It emits no IPC or log records. |
| `fd_close`, `fd_read`, `fd_fdstat_get`, `fd_fdstat_set_flags`, `fd_prestat_get`, `fd_prestat_dir_name`, `path_filestat_get`, `path_open` | `EBADF`. There are no preopens, file handles or input streams. |
| `poll_oneoff` | `ENOSYS`. The spike supports no guest timers or descriptor polling. |
| `sched_yield`, `adapter_monotonic_clock_set_paused` | No effect. |
| `proc_exit` | Traps the component. |

The guest opens no network socket or database. The Kernel fixes the account and checks each named action against the function allowlist, the action's access declaration and its actor bindings. The fixture puts the row rules in the shared `actions.json`.

## Reproduce

Install the pinned Go and Componentize Go releases. Set `KONAE_GO` and `KONAE_COMPONENTIZE_GO` to their executables. Set `KONAE_NODE` to Node 26.0.0 and set `KONAE_STARLING_TOOLS` to an absolute directory for the JavaScript tools. Install the pinned tools with `npm install --prefix "$KONAE_STARLING_TOOLS" @bytecodealliance/jco@1.42.0 @bytecodealliance/componentize-js@0.21.0 esbuild@0.25.12`. Export those variables for the probe.

From the repository root, copy the committed fixture into a clean checkout of the measured revision.

```sh
git fetch origin functions/wasm-cache-and-proof
git worktree add --detach /tmp/konae-go-ipc3 6f37a893
git archive HEAD spikes/go-functions | tar -xf - -C /tmp/konae-go-ipc3
cd /tmp/konae-go-ipc3
npm ci --prefix kernel-rs/functions-runner-wasm
cargo build --locked --manifest-path kernel-rs/Cargo.toml -p kernel
cargo build --release --locked --manifest-path kernel-rs/functions-runner-wasm/Cargo.toml --bin konae-functions-runner-wasm
python3 -B spikes/go-functions/probe.py /tmp/konae-go-proof-new \
  kernel-rs/target/debug/kernel \
  kernel-rs/functions-runner-wasm/target/release/konae-functions-runner-wasm
```

Choose a new output directory. The probe prints HTTP requests and replies without session cookies. It keeps Kernel logs and preparation timings in the output directory.

## HTTP proof

The development Kernel served `/api/go` and `/api/ts` from one app with two signed-in users. Both functions called the same three actions. No action accepted an owner ID from the request.

| Request | Observed on both mounts |
| --- | --- |
| Anonymous `GET` | 401 `authentication-required`. |
| Alice's `GET` and Bob's `GET` | 200. Alice saw `[{"id":1,"quantity":2}]` and Bob saw `[{"id":2,"quantity":4}]`. |
| Bob's `POST {"id":1,"quantity":999}` | 403 `{"code":"function.action-refused","error":"Only the order owner can change it."}`. |
| Alice's `POST {"id":1,"quantity":0}` | 400 `{"error":"invalid_input"}`. The Go handler uses reflection in JSON decoding and struct-tag validation. |
| Alice's `POST {"id":1,"quantity":7}` | 200 `[{"id":1,"quantity":7}]`. A separate GET on the other mount read the new value. |
| Alice's `POST /spin` with `{"id":1,"quantity":999}` | 504 `{"code":"deadline_exceeded","error":"The function exceeded its execution budget."}`. The handler called the mutation before spinning. The next GET still returned quantity 7. |

The probe set a 1,500 ms deadline. Go's timed-out request took 1,504.583 ms and TypeScript's took 1,503.929 ms. The worker answered the next request on the same PID in both cases. Epoch interruption stopped the Wasm invocation and the Kernel rolled back the pending write.

The probe stopped the first Kernel and copied its app directory into a second installation on the same Mac. It started with a separate empty native cache. Alice and Bob signed in with their existing passwords. Alice's `GET /api/go` returned 200 `[{"id":1,"quantity":7}]`, and Bob's returned 200 `[{"id":2,"quantity":4}]`. This moved accounts, rows and action declarations. Both installations used the pinned preparer and Go sources from the same checkout. The app folder carried the Go source marker.

## Paired measurements

Measured on macOS 26.6.1 on an Apple M3 Pro on November 24, 2026. The Kernel had one app worker slot and a two-second idle timeout. Both components started from an empty native cache. The Go toolchain and dependencies were already installed and its build cache was warm. Portable time includes binding generation and the Go build, or ComponentizeJS and Wizer for TypeScript. It excludes the initial TypeScript esbuild step, which took 5 ms. Native time measures the runner's `--compile-component` call in the Kernel's preparation sequence.

The first GET timed the full HTTP response after the previous worker retired. Both components traveled in `InitPrepared` for each worker. The two warm series each made 30 GETs and 30 POSTs on one PID. The client opened a new loopback connection for each request. A GET reads Alice's row. A POST reads the JSON body, updates the row to the same value, reads it and commits a new receipt. The p95 uses the nearest rank. `ps` sampled child RSS after the first GET and after the warm series. RSS includes both native components, shared pages and the runner. The samples exclude transient peaks.

| Measurement | Go | TypeScript |
| --- | ---: | ---: |
| Portable then native preparation, s | 2.519 + 8.932 | 14.168 + 15.013 |
| Portable bytes | 7,750,508 | 13,603,277 |
| Native bytes | 23,343,576 | 50,193,544 |
| First authenticated GET, ms | 437.763 | 451.108 |
| Warm GET p50 / p95, ms | 8.579 / 27.852 | 9.120 / 24.858 |
| Warm POST p50 / p95, ms | 12.080 / 28.128 | 14.692 / 24.333 |
| Worker RSS first / after warm, KiB | 155,296 / 155,872 | 159,088 / 159,664 |

This was one paired run on a shared host. The one-minute load average was 31.76 at the start of the probe and 20.87 after the folder copy check. They include authentication, SQLite, IPC and scheduling. They do not establish a latency or memory advantage for Go in production.

## Cancellation and production work

IPC/3 `Invoke` carries no deadline. `Cancel` reaches the native runner, which interrupts Wasm at an epoch check. A concurrent action or body exchange checks the same cancellation state. Its failure can trap the component without returning to Go. The adapter creates a request-scoped context and checks it before and after each action call. It has no source for the Kernel's cancellation. The current WIT cannot guarantee that `ctx.Done()` fires or that deferred cleanup runs before the supervisor stops the instance. Cooperative cancellation is blocked within this spike's scope. Bounded `slog` was conditional on that check. Outgoing HTTP and `fs.FS` were outside scope.

A production adapter needs a language field or Go entry extension in `functions.json`, with matching Gate and Kernel refusals. It needs a Go preparer behind `KONAE_FUNCTIONS_PREPARER` and a portable component tied to its source and toolchain, so the destination can verify it and compile native code locally. It also needs a versioned way to deliver cooperative cancellation and the shared contract cases run against Go. Those cases should cover initialization, allowed imports, action limits, body and response streaming, refusals, rollback and worker recycling.

## Verdict

Go can use the existing prepared-component and Server Action contract for the measured handler. The same Kernel authenticates, enforces row scope, commits writes and rolls back on deadline for both languages. The Go guest imports the same host interface.

The spike proves folder mobility with the fixture preparer available at the destination. A self-contained Go app release and cooperative Go cancellation still need the production work above.

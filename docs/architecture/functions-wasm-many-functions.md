# StarlingMonkey memory with many functions

A worker keeps one linked component per function it has served, least recently used first. Init checks and retains the read-only descriptors for the app version. A request loads the component it names from that descriptor the first time, with a file mapping instead of a copy into anonymous memory. Later requests for any loaded function reuse it, including when two names share a device and inode. Each request still instantiates a fresh Store, and the worker drops it right after sending the response. Nothing of a request survives it.

The mapped bytes of all loaded components stay within the worker's RSS limit minus its guest memory limit and a 16 MiB reserve, 176 MiB with the default 256 MiB and 64 MiB limits. Every mapped page can become resident and the executor counts resident file pages, so this bound holds whatever pages a handler touches. A load evicts the least recently used components until the new one fits, and at most 8 stay loaded, since each holds a duplicate descriptor under the worker's limit of 64.

The Kernel verifies each prepared file once per release and keeps the verified descriptor in the release pin. A spawn passes duplicates of those descriptors, so it hashes no native file. The runner checks native compatibility and links the allowed host imports when it first loads each image. Eviction and reload work from the inherited descriptor without opening a path or compiling during a request. The app folder, the preparation cache format and the IPC messages stay the same.

## Baseline

I ran the unmodified `e162cc7f` runner on an Apple M3 Pro with 18 GiB of RAM and macOS 26.6.1. The direct IPC probe sent `InitPrepared` with 1, 3, 6 or 18 distinct inodes. Each contained the same 50,236,240-byte prepared StarlingMonkey image for a handler that returns `ok`. Cloning the file to distinct inodes exercises the baseline's per-component loading and keeps the code and guest workload constant. I sent one GET invocation to each name in sequence.

I sampled RSS with `proc_pidinfo(PROC_PIDTASKINFO)`, the same reading the executor uses on macOS. The probe attempted a sample every 2 ms while waiting for each reply and took a separate snapshot after each reply. I used `vmmap -wide -noCoalesce -interleaved` for the size of anonymous executable mappings and the read/write range within Wasmtime's linear memory pool. The latter measures the guest's accessible linear memory. It excludes virtual address guards and says nothing about how many pages the host currently keeps resident.

| Functions | Ready RSS, MiB | Peak sampled Init RSS, MiB | RSS range after GETs, MiB | Executable mappings at Ready / after each GET, MiB | Guest linear memory at Ready / after each GET, MiB |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 102.19 | 102.19 | 24.48 | 18.16 / 18.16 | 0 / 9.06 |
| 3 | 200.86 | 200.86 | 24.59 to 24.69 | 54.47 / 54.47 | 0 / 9.06 |
| 6 | 196.14 | 258.06 | 24.72 to 25.00 | 108.94 / 108.94 | 0 / 9.06 |
| 18 | 389.66 | 398.56 | 20.09 to 25.09 | 326.81 / 326.81 | 0 / 9.06 |

macOS reported anonymous pages in the `vmmap` SWAP column between snapshots. The executable mappings stayed in place even when the measured RSS fell. Each native image includes 18.16 MiB of executable instructions and other sections that bring the image to 47.91 MiB. The baseline's file read buffer and Wasmtime's copy into anonymous memory can both contribute to Init RSS.

The executor checks RSS in `Worker::receive` while waiting for `Ready`, at least once per 5 ms receive interval while scheduled. Six images crossed 256 MiB in the sampled run and 18 crossed it before there was any guest linear memory. The direct IPC driver leaves that supervisor check out so it can observe every request. All 28 invocations returned 200 with the same 64 MiB guest limit. A replay through `Worker::spawn_prepared_with_policy` confirmed the refusal. The baseline got `worker_memory_limit` at Init with six images after 122 ms and with 18 after 172 ms. The fixed runner reached Ready for all four counts, then returned 200 for every invocation with the default heap and RSS limits and a 1 s budget per request.

## Decision

Keep one linked component per function in each worker, loaded from a file mapping, and bound the set by mapped bytes. Turn copy-on-write memory images back on for Linux. macOS already compiled with them but, loading from a copy in memory, got no image, so macOS instantiation changes too. I did not measure macOS. Verify each prepared file once per Kernel process and release.

### What the switch cost

The earlier design kept one image per worker because six or more images read into anonymous memory crossed the 256 MiB RSS cap at Init. That image cost each switch between functions a full read, deserialize and link. I measured it on Linux arm64 with Kaminando, alternating requests to `patients` and `dashboard` 110 ms apart. On `functions/remove-shutdown-hook` every one of 600 alternating requests reloaded, and the reload took a median 27.7 to 28.4 ms per session.

Wasmtime 38 can map a native file it opens by path, but the worker runs as another user and the cache files are 0600 and owned by the Kernel user. Reopening an inherited descriptor through `/proc/self/fd/3` as the worker user returned `Permission denied` on Linux, while reading the descriptor itself worked. `Component::deserialize_raw` would accept memory the runner maps itself. From the Wasmtime source, I read that it needs a custom code-memory handler to make the text executable, and that its memory images would come from a memfd because Wasmtime does not know the memory came from a file. I did not build that variant. `Module::deserialize_open_file` takes an open file, and `kernel-rs/vendor/wasmtime` adds the same method for components, which goes through Wasmtime's own file mapping. [PATCHES.md](../../kernel-rs/vendor/wasmtime/PATCHES.md) records the change.

A file-backed load also gives Wasmtime the file for linear memory images, so it maps them from the native file and needs no memfd. The Linux engine had turned copy-on-write images off because Wasmtime wrote them to a memfd and workers run with a zero file-size limit. Copy-on-write is a compile setting, so it changes the native target fingerprint and the Kernel recompiles cached components on first start after an upgrade.

### Measurements on Linux

The host was Docker Desktop's linuxkit 7.0.14 aarch64 VM with 9 vCPUs on a shared Mac, with a load average of 2 to 6. Release builds carried temporary timing marks. The before build was the runner from `functions/remove-shutdown-hook` with this branch's Kernel and a temporary switch that skipped the release pin, so each spawn verified every file as the base branch does. In the final batch that Kernel also hashed alias keys with `ring`. The Wasm worker ran under the shipped policy: UID 10002, no capabilities, a file-size limit of 0 and a 24 GiB address-space limit. Kaminando used `new TrieRouter()`. I ran three sessions of each build in the order before, copy-on-write off, copy-on-write on, and repeated that order three times. Each cell is the range of session p50s in ms. All 11,060 requests across this batch and the final one below returned their expected status.

| Case | Before | After, copy-on-write off | After, copy-on-write on |
| --- | ---: | ---: | ---: |
| Read, 110 ms apart, 200 per session | 18.3 to 18.4 | 16.9 to 18.6 | 17.4 to 18.0 |
| Read, back to back, 110 | 4.8 to 5.5 | 4.9 to 5.3 | 4.6 to 5.6 |
| Write, 200 | 25.1 to 25.7 | 23.9 to 26.3 | 23.8 to 25.8 |
| Alternating `patients` and `dashboard`, 200 | 37.6 to 38.3 | 17.9 to 18.0 | 17.5 to 17.7 |
| Cold `patients`, 30 new workers, p50 | 147.8 to 167.3 | 41.2 to 42.0 | 40.2 to 40.8 |
| Cold `patients`, max | 197.5 to 377.0 | 63.1 to 69.8 | 49.9 to 76.7 |

The before build verified every file on each spawn, as `functions/remove-shutdown-hook` does. Its cold requests spent a median 109 to 114 ms in that verification, 2.7 to 3.3 ms spawning and 23 to 35 ms loading. After the change a cold request spent 9 to 10 ms before the spawn, 5.7 ms spawning and 6.6 to 7.6 ms mapping and linking the component. The 9 to 10 ms was SHA-256 of 1.9 MB of bundle source with the portable `sha2` code, which computes the alias keys. The Kernel now hashes them with `ring`, which uses the CPU's SHA-256 instructions, and the final build below spends 1.5 ms there.

| Worker measure | Before | Copy-on-write off | Copy-on-write on |
| --- | ---: | ---: | ---: |
| Instantiate p50, read 110 ms apart | 2.66 to 2.79 ms | 2.21 to 2.81 ms | 0.08 to 0.09 ms |
| Minor faults during instantiate | 139 | 139 | 1 |
| Minor faults per request | 157 | 157 | 454 |
| VmRSS with one function loaded | 76.6 MB | 54.0 MB | 33.6 MB |
| VmRSS with two functions loaded | 76.9 MB | 84.3 MB | 52.8 MB |
| VmRSS after requests to all four functions | 62.0 MB | 130.2 MB | 85.5 MB |

With copy-on-write on, each loaded Kaminando function added 16 to 19 MB of resident file pages, and anonymous memory stayed at 3.3 MB. RssShmem was 0 kB in every snapshot and VmRSS equalled RssAnon plus RssFile, so the worker held no memfd pages. None of the copy-on-write sessions lost a request, and a memfd write under the zero file-size limit would have killed the worker. With it off, the worker copied the 10 MB memory image into every instance, and four functions reached 130 MB. Copy-on-write trades the copy for more page faults during the handler, which the HTTP times above absorb.

Eighteen Kaminando functions would not fit without a bound, by inference. I gave one worker 18 distinct copies of the four Kaminando images on tmpfs and a bound of 512 MiB, which kept 8 of the 57.3 MB images. RSS rose by about 7.5 MB per image for handlers whose Server Actions returned null and settled at 80.5 to 82.6 MB. At the 7.5 MB per image of that probe, 18 would need about 142 MB and fit. Full Kaminando requests left 16 to 19 MB per function resident in the rows above, and at that rate 18 loaded functions would need about 300 to 360 MB, over the 256 MiB cap. Both figures are inferences, and the final build never ran with 18 functions. Requests that had to map and link their component again took 3.8 to 6.4 ms, against 3.2 to 4.3 ms when all four components stayed loaded.

The 176 MiB bound keeps three 57.3 MB images. Two functions alternating never reload, and a request for a fourth function evicts the least recently used one.

### The final build

I ran the final runner and Kernel against the before build twice more, interleaved, under the same policy and app.

| Case | Before | Final |
| --- | ---: | ---: |
| Read, 110 ms apart | 16.9 to 18.0 | 17.8 |
| Read, back to back | 4.9 | 4.7 to 5.3 |
| Write | 24.4 to 24.8 | 24.8 to 25.2 |
| Alternating `patients` and `dashboard` | 38.6 | 17.3 to 17.6 |
| Cold `patients`, p50 | 139.8 to 142.9 | 35.0 to 35.2 |
| Cold `patients`, max | 160.2 to 168.7 | 46.7 to 50.5 |
| Round robin over all four functions, 40 requests | 37.1 to 38.9 | 17.7 to 17.9 |

None of the 400 alternating requests on the final build reloaded a component. The round robin over four functions reloaded on 38 of 40 requests in each session, as a three-image bound must, and each reload took a median 1.56 to 1.63 ms. The worker's RSS after it was 56.1 MB, with 53.1 MB of file pages and 2.9 MB anonymous.

A cold request on the final build spent 1.5 ms before the spawn, 6.0 to 6.4 ms spawning and 7.4 to 7.6 ms loading the component. Spawning took 2.1 ms in the before build. The difference follows the descriptors and not the runner. The final runner given freshly verified descriptors spawned in 2.3 ms, and the before runner given pinned duplicates spawned in 6.0 ms. A fast spawn came right after about 110 ms of hashing. In the first batch the after builds hashed alias keys for 9 to 10 ms just before spawning and still took 5.6 to 6.1 ms, so a short burst of work did not make the spawn fast. The cause of the 4 ms is unresolved.

### What the earlier decision still says

The baseline below explains why images read into anonymous memory could not share a worker, and why macOS compiles without native unwind records. Both still hold. The file mapping removes the read buffer and the anonymous copy, so the bound now counts mapped file bytes instead.

## File verification before worker launch

The first `konae dev` run with the fixed worker and all 18 spike functions returned 504 `deadline_exceeded` on every route. Usage recorded zero handler time. The Kernel spent most of the budget before Ready reading and verifying about 846 MiB of native files.

I timed the same 64 KiB file reads and SHA-256 computation as the Kernel against the prepared cache. A single reader took 1,103 ms and 841 ms. Two readers took 487 ms. Four readers took 195 ms and 283 ms. The Kernel now uses up to four readers for apps with more than four functions. It checks each alias and hashes each open file before passing that same read-only descriptor to the worker. Small apps still verify their files in order.

That verification ran on every spawn until the release pin kept the verified descriptors. Preparation at publish, import or startup verifies each file and pins it with a shared lock. A spawn duplicates the pinned descriptor, and only a file missing from the pin is read and hashed, once, before the pin keeps it too. The cache directory is 0700 and owned by the Kernel user, and the Kernel installs objects by renaming new files into place. A later rename or eviction cannot reach a descriptor a release already holds. Whoever could write the bytes of a pinned file in place could also rewrite its alias record next to it, so hashing again on each spawn protected against no writer the pin admits. The cost is that damage to a pinned file after verification, such as an in-place write by another process of the Kernel user, now reaches workers until the next release or Kernel start. No Kernel code writes a cache object in place.

The first two requests in the run with parallel verification timed out before worker initialization. The first request was parsing all JavaScript bundles again. The Kernel now checks their hashes against the metadata it already validated at publish or startup. The release and startup paths still parse every bundle. The request path still checks the manifest, file layout and all bundle digests.

## Node compatibility over HTTP

I built the 18-function Node compatibility spike with `bun spikes/node-compat/build.mjs "$spike"`. The Rust helper prepared the development bundles. The fixed runner's `--compile-component` produced the native files. I primed a private cache and started `bun scripts/konae.ts dev --dir "$spike/cli"` with the fixed Kernel and StarlingMonkey binaries. The Kernel checked the prepared cache and kept the default 1 s deadline.

I sent one GET per route after startup and compared each successful response body with the spike's expected value. The first request had a fresh worker. Each subsequent route used its component for the first time. After `/api/jose` timed out, the Kernel launched a second worker for `/api/bufferEvents`.

| GET path | HTTP | First request, ms |
| --- | ---: | ---: |
| `/api/zod` | 200 | 318.05 |
| `/api/hono` | 200 | 26.83 |
| `/api/dateFns` | 200 | 23.76 |
| `/api/uuid` | 200 | 22.02 |
| `/api/nanoid` | 200 | 28.24 |
| `/api/jose` | 504 | 1,002.45 |
| `/api/bufferEvents` | 200 | 254.20 |
| `/api/stream` | 200 | 26.80 |
| `/api/createHash` | 200 | 25.06 |
| `/api/dependencyMode` | 200 | 24.09 |
| `/api/web` | 200 | 29.53 |
| `/api/modules` | 200 | 22.64 |
| `/api/bareBuiltin` | 200 | 20.19 |
| `/api/npmProcess` | 200 | 21.74 |
| `/api/commonJsEvents` | 200 | 22.97 |
| `/api/dynamicBuiltin` | 200 | 39.59 |
| `/api/reexportBuiltin` | 200 | 36.93 |
| `/api/typeOnlyBuiltin` | 200 | 33.30 |

On separate starts of the same 18-function app, `/api/web` returned 200 as the first function request in 933.42 ms. An earlier cold attempt returned 504 in 1,016.50 ms, with 842 ms recorded in worker initialization. The first request to `/api/jose` on its own fresh start returned 504 in 1,005.21 ms.

`GET /api/jose` returned `{"code":"deadline_exceeded","error":"The function exceeded its execution budget."}`. The Kernel recorded the timeout during the invocation. I ran the exact prepared JOSE component three times on each worker build through direct IPC without a parent deadline. All six replies were 200 with `{"ES256":"konae","RS256":"konae"}`. They used 1.54 to 1.87 seconds of process CPU per call on this Mac, measured with `proc_pid_rusage` and the Mach timebase. A five-second stack sample placed the main thread in guest code under `Invocation::invoke`. The 18-route acceptance check still needs JOSE to finish within 1 s.

## Six resources over HTTP

I opened the same app folder with the Kernel binary on each runner. Six TypeScript handlers read orders, customers, inventory, shipments, invoices and returns. Each uses an anonymous named Server Action with a `LIMIT 10` query against its own SQLite table. The six first requests and 24 further requests returned 200 on each runner. For example, `GET /api/orders` returned `{"resource":"orders","rows":[{"id":1,"label":"orders-1"}]}`.

I took the idle sample one second after the sequential first requests. The load sent four sweeps of the six routes with two concurrent clients. There were two worker processes under load in both runs. The combined peak sums worker RSS within a single sample and can count shared pages for both workers. The timings include HTTP and SQLite.

| Runner | Idle RSS, MiB | Peak RSS per worker, MiB | Peak combined RSS, MiB | Cold first GET, ms | 24 GETs elapsed / slowest GET, ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| deno_core | 16.84 | 21.97 | 42.83 | 204.70 | 228.98 / 69.42 |
| StarlingMonkey | 107.52 | 107.75 | 214.88 | 192.59 | 595.67 / 162.85 |

## Streaming before and after the request Web APIs

The shared Mac's trunk gate expired the 60 s budget in `body_chunks_keep_their_bytes_under_the_default_heap` after 29,884,416 bytes. I compared the first parent of the merge, `1ddce22f`, with `e162cc7f`. This includes the runner and preparer changes from `78af201b` and `c3831834`. The N3 tip, `089b6c86`, changes only the Kernel's validation and shared cases. Both release binaries used the same StarlingMonkey engine and Wasmtime 38.0.4. I prepared each component with the helper from its revision and used the same executor to run both.

I timestamped each call to the parent's body reader and measured the interval between successive 64 KiB chunks. That interval includes IPC, delivery to the guest and work the handler performs before asking for more. Each run started a fresh worker, sent 256 chunks and verified the response's length, first and last byte, and checksum. I interleaved five runs per side and mode after the builds and other suites in this worktree finished. The 11-core Mac was shared. Aggregate CPU idle during the checksum runs ranged from 38% to 61%. I used the worker's task CPU counters to distinguish its CPU time from elapsed time.

| Mode | Before, median chunk interval (range), ms | After, median chunk interval (range), ms | Before / after, worker CPU per chunk, ms |
| --- | ---: | ---: | ---: |
| Read and count bytes | 0.212 (0.204 to 0.220) | 0.206 (0.198 to 0.220) | 0.252 / 0.237 |
| Read and checksum every byte | 27.164 (27.058 to 27.645) | 27.163 (26.938 to 29.325) | 27.006 / 26.992 |

The ranges describe the median chunk interval from each run. The bytes-only handler removes the per-byte checksum loop and keeps the same request stream. The checksum loop dominates both builds. The measurements show no per-chunk slowdown from the Web API changes.

With the original fixture and its 60 s budget, both workers checked all 100,000,000 bytes and returned `{"total":100000000,"first":0,"last":245,"checksum":4078523648}`. The run before N3 took 41.40 s elapsed and 40.72 s of worker CPU. The run after N3 took 40.60 s elapsed and 40.16 s of worker CPU. The Mac reported 66% and 72% aggregate idle during those runs.

To isolate the effect of CPU availability, I repeated the full transfer with only the benchmark worker paused for 160 ms after each 40 ms run window. The pre-N3 worker returned `deadline_exceeded` after 23,592,960 bytes at 60.005 s. The post-N3 worker did the same after 21,757,952 bytes at 60.004 s. The two runs reproduce the failure by withholding execution time. The checksum needs about 41 s of worker CPU against the 60 s wall deadline. The comparison supports host load as the cause of the gate failure and calls for no change to the streaming path.

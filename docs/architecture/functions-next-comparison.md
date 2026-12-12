# Konae Functions and Next.js HTTP performance

With eight requests in flight, one shared entry and eight workers, Konae reached 83.8% of Next.js throughput for authenticated reads and 141.2% for authenticated writes. With the default two workers, it reached 60.6% and 65.5%. Next.js had lower median latency for individual requests.

## Linux HTTP comparison on December 12, 2026

The [Docker benchmark](functions-performance.md#run-the-paired-http-benchmark) ran [Konae at 325af549](https://github.com/danibram/konae/commit/325af549619cfc9ca7998a17c3a6740163bf245e) and Next.js 16.4.6 on Node 26.0.0 in the same Linux ARM64 VM with nine virtual CPUs. Both used the same Hono 4.13.13 handlers, session cookies for 48 synthetic accounts and separate copies of the same local SQLite data. A read returned 20 rows. A write committed a row and an idempotency receipt. The client checked the responses and read back the stored rows and files.

The table shows authenticated operations per second in **Konae / Next.js** order. The reference profile admits eight requests per Deployment. With two workers the Kernel lets one mutating Function with Actions run at a time. With eight it allows four. A shared entry routes the same four Function declarations through one Wasm component.

| Concurrent requests | Workers | Entries | Reads/s | Read ratio | Writes/s | Write ratio |
| ---: | ---: | --- | ---: | ---: | ---: | ---: |
| 8 | 2 | One shared | 2,274.5 / 3,750.7 | 60.6% | 1,047.4 / 1,599.0 | 65.5% |
| 8 | 2 | Four separate | 2,243.9 / 3,975.1 | 56.4% | 1,016.5 / 1,594.8 | 63.7% |
| 8 | 8 | One shared | 3,142.8 / 3,752.4 | 83.8% | 2,067.0 / 1,463.5 | 141.2% |
| 8 | 8 | Four separate | 2,964.4 / 3,793.1 | 78.2% | 2,031.0 / 1,379.5 | 147.2% |
| 24 | 4 | One shared | 3,009.9 / 4,338.7 | 69.4% | 1,765.4 / 1,623.3 | 108.8% |
| 24 | 4 | Four separate | 2,622.3 / 4,596.2 | 57.1% | 1,775.1 / 1,657.3 | 107.1% |

Each run alternated server order for five rounds of 144 requests per operation and server. The 24-request profile raises admission to 32 and uses four workers. All three configurations completed without capacity refusals.

We ran the eight-worker configuration twice. The table divides each server's median throughput over all ten rounds. For shared reads, the two runs reached 81.4% and 79.0% separately. Konae reached at least 80% of Next.js read throughput in seven rounds with one shared entry and four rounds with separate entries. Writes exceeded Next.js throughput in every round with both layouts.

With one request in flight, a shared entry and eight workers, Konae's median authenticated read took 1.046 ms versus 0.336 ms for Next.js. The corresponding writes took 1.250 ms and 0.768 ms. These medians pool 1,440 samples per operation and server. Timings cover loopback HTTP after warmup and exclude S3, startup and browser rendering.

## Original macOS comparison

In the original macOS run, Next.js had lower latency for every read, write, and authenticated upload case at one or eight in-flight operations. At 24 concurrent record requests, Konae's default per-Deployment admission limit refused part of the load. Raising admission and worker slots removed the refusals in this test. With that setting, the public read p50 was close on both servers, and Next.js completed more requests per second with a shorter tail.

The [December 1 comparison](functions-release-comparison.md) ran the reference on Linux with 0.13.0 and the Kernel at `e2c85f3f`.

### Workload and verification

Both servers ran on the same Apple M3 Pro with 11 logical CPUs, macOS 26.6.1 arm64, and local SQLite and file storage. Konae used release binaries from `3f11cab4`, StarlingMonkey, IPC/4, and the loopback development policy. Next.js 16.4.6 used Node.js 26.0.0, `next build`, and `next start`. The dynamic Route Handler used the same Hono 4.13.13 handler and `TrieRouter` as Konae. [Next.js Route Handlers](https://nextjs.org/docs/app/getting-started/route-handlers)

Both servers read 20 indexed rows from the same synthetic dataset of 12,544 rows. Authenticated operations used session cookies from 48 synthetic app accounts and scoped the SQL to the actor. Next.js verified the cookie with a lookup against a copy of the same identity SQLite database. Both servers committed the row and idempotency receipt in one SQLite transaction. Next.js reused a SQLite connection and prepared statements. Konae applied its normal Functions admission, fresh request Store, action validation, and Usage.

The driver reused HTTP connections and kept the selected number of operations in flight. It alternated server order across five sessions. Each record or upload batch checked the HTTP response. The driver read back every successful write and checked the size and SHA-256 of every uploaded file. The two profiles offered 25,400 operations in all. The default profile accounted for 2,602 `503 queue_full` responses, with zero unexpected failures. Startup and session creation took place before timing.

The p50 and p95 values use pooled samples in milliseconds. Refusals have their own counts and timings. Operations per second use the median completed throughput across the five sessions. The archived full summary (`spikes/functions-next/results/summary.json`), raw samples (`default.json`, `tuned.json`), and fixture (`spikes/functions-next/README.md`) live in git history prior to v0.18.1.

### Reads and writes at one or eight in-flight requests

Each table cell gives p50 / p95 in milliseconds. Both servers completed all 720 operations in each case.

| Operation | Konae, 1 | Next.js, 1 | Konae, 8 | Next.js, 8 |
| --- | ---: | ---: | ---: | ---: |
| Public read | 3.15 / 4.64 | 0.39 / 0.85 | 3.95 / 67.57 | 2.15 / 5.11 |
| Authenticated read | 3.66 / 5.36 | 0.34 / 0.81 | 9.68 / 54.13 | 1.94 / 4.59 |
| Public write | 4.25 / 5.09 | 0.37 / 0.75 | 10.00 / 78.88 | 2.42 / 5.92 |
| Authenticated write | 4.67 / 6.37 | 0.40 / 0.86 | 12.44 / 78.42 | 2.67 / 5.81 |

At one in-flight request, Next.js had an 8.0 to 11.6 times lower record p50. The authenticated path added about 0.51 ms to Konae's read p50 and 0.42 ms to its write p50 in this fixture. The Next.js read ranges overlap across sessions for the two access modes.

### Admission at 24 in-flight requests

Each server received 720 operations per case and profile. The default Kernel had two workers and eight admissions per Deployment. The second profile used four workers and 32 admissions. Both changes were applied together. Next.js ran with the same settings in both profiles.

Entries in the throughput columns count completed operations per second. The client immediately replaced completed operations and refusals, so the refusal counts describe this closed-loop workload.

| Operation | Konae default refused | Konae default ops/s | Konae tuned ops/s | Next.js ops/s in tuned run | Konae tuned p50 / p95 ms | Next.js p50 / p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Public read | 676 | 304.9 | 795.7 | 3413.9 | 5.78 / 110.96 | 6.03 / 11.78 |
| Authenticated read | 630 | 244.3 | 716.6 | 3383.0 | 18.53 / 91.20 | 6.42 / 11.66 |
| Public write | 679 | 238.3 | 544.7 | 2532.5 | 15.57 / 187.98 | 8.76 / 15.33 |
| Authenticated write | 617 | 170.1 | 529.5 | 2370.5 | 19.68 / 144.08 | 9.09 / 16.71 |

The tuned profile completed all 2,880 Konae record operations. Its public read p50 was 5.78 ms against 6.03 ms in Next.js. The same case had a p95 of 110.96 ms against 11.78 ms and completed 796 against 3,414 operations per second.

### File uploads

Konae Files and the authenticated Next.js route both reserved an upload over HTTP and sent the bytes in a second request. Both verified the SHA-256, synced the bytes, and recorded the file before replying. Konae used the Kernel Files endpoint, which also enforces quotas and records upload metadata, Usage, and audit. Next.js used a SQLite file index. All 60 measured files per server and case were stored and verified. Each cell gives p50 / p95 in milliseconds.

| File size | Konae, 1 | Next.js, 1 | Konae, 8 | Next.js, 8 |
| --- | ---: | ---: | ---: | ---: |
| 16 KiB | 19.89 / 24.25 | 7.81 / 11.71 | 93.34 / 130.04 | 33.04 / 41.79 |
| 512 KiB | 21.87 / 28.80 | 9.54 / 12.67 | 94.82 / 115.56 | 35.30 / 46.89 |
| 2 MiB | 25.91 / 31.74 | 11.99 / 16.77 | 100.13 / 130.57 | 52.62 / 73.46 |

Files requires a session to upload a file, including a public file. The protected Next.js route had the same requirement. Both paths refused all 320 signed-out attempts per concurrency level. Konae's refusal p50 was 0.19 ms at one in-flight request and 0.39 ms at eight. Next.js returned the refusal in 0.30 ms and 1.36 ms.

The separately configured public Next.js route accepted a file in one PUT. It stored all 60 files per case. Its timings describe a public-upload policy.

| Public Next.js upload | p50 / p95, 1 | p50 / p95, 8 |
| --- | ---: | ---: |
| 16 KiB | 7.12 / 8.89 | 30.24 / 39.30 |
| 512 KiB | 8.51 / 10.90 | 34.24 / 41.38 |
| 2 MiB | 11.21 / 15.35 | 52.73 / 63.24 |

### Scope

The figures apply to this synthetic workload on loopback and local storage. The run covers the HTTP and storage paths after app preparation, including demand for more than one worker. The S3 confirmation path, cold preparation, browser rendering, and network latency are outside this workload. The Kernel's native Linux runner comparison covers a separate workload. [Functions performance](functions-performance.md)

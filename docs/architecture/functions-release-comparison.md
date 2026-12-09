# Functions and S3 after 0.13.0

Measured on December 1, 2026. [Aggregates and trial ranges](../../spikes/functions-performance/release-comparison-2026-12-01/summary.json) · [Raw S3 samples](../../spikes/functions-performance/release-comparison-2026-12-01/legacy-s3.jsonl)

This comparison uses the published 0.13.0 Kernel at `5081f49a` and the Kernel release build from `e2c85f3f`. The Kernel and benchmark driver sources match the integrated `main` at `5baf8174`. Both ran in the same Docker Desktop ARM64 Linux VM with nine CPUs and LinuxKit 7.0.14. Both used the same packaged StarlingMonkey runner and preparer. Their source and dependencies matched between revisions.

| Binary | SHA-256 |
| --- | --- |
| 0.13.0 Kernel | `f219bebfc6758c7154863058c2b5f4566347ca2613dfe3132fcf540a3ad98a92` |
| Current Kernel | `380328d68ab4d28e88fe6fa7c93aae849e2f9360349935308ecea16909753f17` |
| StarlingMonkey runner | `aa0343b76e3c51cabbf6aa020d4ca113167bf067d207f00f0a12e4f7d4541e52` |
| Wasm preparer | `75199111227ddea74b8914fa5576a39966d48659205c5fab16b31d5557e0bda3` |

## Protected Server Action writes

Five trials per version used an isolated MinIO bucket for each fixture. Each trial alternated one client with eight concurrent clients. The S3 proxy added either 0 or 15 ms to each request. The test used the legacy single-app recovery configuration with active file storage on disk. It read back every committed key for its owner and confirmed a second account could read none. All 20 trials passed. Each version and delay includes 30 isolated writes and 240 writes in bursts.

| Added delay per S3 request | Clients | 0.13.0 HTTP p95 | Current HTTP p95 | S3 requests per burst, before / after | Head publications per burst, before / after |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0 ms | 1 | 217 ms | 225 ms | 6 / 6 | 1 / 1 |
| 0 ms | 8 | 1,625 ms | 963 ms | 48 / 24 | 8 / 2 |
| 15 ms | 1 | 336 ms | 339 ms | 6 / 6 | 1 / 1 |
| 15 ms | 8 | 2,535 ms | 1,420 ms | 48 / 24 | 8 / 2 |

The concurrent p95 fell by 41% with no added delay and by 44% with 15 ms added. At 15 ms the five concurrent trial p95s ranged from 2,050 to 2,563 ms in 0.13.0 and from 1,075 to 1,448 ms in the current Kernel. The isolated-write ranges overlapped. The writer groups queued eligible mutations, so the eight replies wait on two head publications in this workload. The proxy reproduces a controlled delay in the VM. [Write confirmation and recovery](../adr/0018-s3-holds-the-confirmed-sqlite-history.md#authoritative-wal-history-and-conditional-head)

## Functions and Next.js on local storage

The [functions-reference/v1 workload](../../spikes/functions-next/README.md) ran five paired rounds per layout and revision with two Function worker slots. The driver alternated Konae and Next.js requests within each scenario. It ran the separate layouts in four blocks, with two rounds on 0.13.0, two on the current Kernel, three more on the current Kernel and three on 0.13.0. Next.js 16.4.6 ran on Node.js 26.0.0. Konae used its development worker policy inside the VM.

Each server verified 2,906 rows and 362 files in each separate layout. The current shared layout verified 2,893 rows and 361 files per server. The extra rows and file in the separate layouts came from starting the verification probes twice. The cases below used concurrency eight. Each row for SQL requests has 720 successful samples per server, layout and Kernel revision. The 512 KiB upload case has 60. The driver verified every response and read back the persisted rows and files.

| Case | Konae 0.13.0 separate p95 | Current Konae separate p95 | Current Konae shared p95 | Next.js p95 during the current separate run |
| --- | ---: | ---: | ---: | ---: |
| Public read | 62.9 ms | 72.0 ms | 75.3 ms | 5.3 ms |
| Authenticated read | 58.5 ms | 64.8 ms | 72.1 ms | 4.5 ms |
| Public write | 82.1 ms | 70.9 ms | 77.0 ms | 13.5 ms |
| Authenticated write | 72.8 ms | 76.0 ms | 70.0 ms | 11.0 ms |
| Authenticated 512 KiB file upload | 219.6 ms | 63.1 ms | 58.9 ms | 68.6 ms |

The before and after ranges of session p95s overlapped in these cases. Public-write p95 in Next.js also moved from 31.5 ms in the 0.13.0 blocks to 13.5 ms in the current blocks. The overlapping ranges leave the local-storage comparison inconclusive. The S3 experiment above held the protected write workload and injected delay fixed.

## Shared entry preparation

The current separate layout prepared four native components totaling 191.2 MiB. The same four Function declarations sharing one entry prepared one native component of 47.8 MiB. The Kernel still checked each declaration's access and Server Actions.

| Preparation | Separate entries | Shared entry |
| --- | ---: | ---: |
| Boot with an empty native cache | 68.2 to 68.3 s | 16.3 s |
| Boot after changing one entry | 17.6 to 18.0 s | 18.7 s |

The shared layout has one boot sample in each case. Each separate-layout range has two. Both layouts produced one new native component after the edit. The cache object count and size come from the verified artifacts. The boot timings include startup and preparation. [Sharing an entry](../adr/0017-typescript-functions-and-wasm-runner.md#engine-independent-adapters-and-starlingmonkey-default)

## Packaged runners on native Linux

The workflow also ran the synthetic Hono fixture on native Ubuntu 24.04. Each architecture measured 1,300 verified HTTP requests across five sessions per runner. The warm columns give StarlingMonkey p50 divided by deno_core p50. The alternating column uses the larger ratio of the two routes.

| Architecture | Warm GET ratio | Warm POST ratio | Alternating ratio | StarlingMonkey cold max, ms |
| --- | ---: | ---: | ---: | ---: |
| amd64 | 0.458 | 0.556 | 0.447 | 20.67 |
| arm64 | 0.526 | 0.621 | 0.534 | 20.87 |

Both architectures met the ADR's 1.5× warm limit and 250 ms cold limit. The samples identify the CI merge checkout `a2cbf08d`, which uses the same Kernel source as `e2c85f3f`. [CI run](https://github.com/danibram/konae/actions/runs/46653266442) · [amd64 samples](../../spikes/functions-performance/native-linux-2026-12-01/amd64.json) · [arm64 samples](../../spikes/functions-performance/native-linux-2026-12-01/arm64.json)

# Linux ARM64 reference

The `functions-reference/v1` workload ran in Docker Desktop's ARM64 Linux VM. The Kernel and runner used the development worker policy. Both layouts ran five paired rounds against Next.js 16.4.6 on Node.js 26.0.0. The driver verified 2,893 written rows and 361 files on each server in each layout.

| Case | Konae separate p95, ms | Next.js paired p95, ms | Konae shared p95, ms | Next.js paired p95, ms |
| --- | ---: | ---: | ---: | ---: |
| Public read | 72.24 | 5.35 | 57.90 | 5.74 |
| Authenticated read | 59.19 | 5.52 | 46.54 | 4.67 |
| Public write | 84.23 | 39.98 | 80.75 | 18.29 |
| Authenticated write | 78.35 | 33.73 | 75.71 | 24.32 |
| Public byte ingress, 512 KiB | 60.24 | 16.07 | 57.85 | 6.41 |
| Authenticated byte ingress, 512 KiB | 72.03 | 22.32 | 58.55 | 10.12 |
| File upload, 512 KiB | 85.64 | 118.84 | 89.09 | 51.61 |
| Anonymous upload refusal | 0.94 | 4.64 | 0.90 | 4.60 |
| Three authenticated reads | 12.45 | 3.09 | 11.76 | 2.04 |

The concurrent read and write cases have 720 samples per server and layout. The 512 KiB cases have 60 each. The triplet reports the time until the last of three reads returns.

| Native preparation | Separate | Shared |
| --- | ---: | ---: |
| Cache objects | 4.00 | 1.00 |
| Cache size, MiB | 191.21 | 47.80 |
| First boot, s | 73.51 | 19.48 |
| Boot after editing one entry, s | 18.76 | 23.98 |

Each boot time is one sample. The edit produced one new component in either layout. The component counts and sizes transfer directly to this fixture's cache. Latency varied between runs, including for the unchanged Next.js service.

The report identifies the release binaries by SHA-256.

| Binary | SHA-256 |
| --- | --- |
| kernel | `52e745f19b3b8ccd92c4d36cb1bdb683dfcfe19178139d6969b6a6407fbaedb1` |
| runner | `a98b8283484431d4ca4567cf5505bc71ece192ea9c4b3deddff86a8efc48f486` |
| preparer | `03a4771e0b4c0db7e0545d9b7cefa36ccd3aa2d9fe2365ed3185cf71a15194ea` |

## Worker slots

The shared layout ran the reference profile again with four worker slots. The workload, binary digests and access rules stayed the same. Each row has 720 verified requests per server.

| Case at concurrency 8 | Konae two slots p95, ms | Konae four slots p95, ms | Next.js paired with four slots p95, ms |
| --- | ---: | ---: | ---: |
| Public read | 57.90 | 29.27 | 6.09 |
| Member read | 46.54 | 23.98 | 4.53 |
| Public write | 80.75 | 36.56 | 16.52 |
| Member write | 75.71 | 34.75 | 17.79 |

The separate layout also ran the tuned profile at concurrency 24 with four slots and 32 admissions. Each server completed all 2,880 operations. That profile exercises a different offered load.

# Historical copies run per app in object storage

Status: proposed. Amends [ADR-0008](0008-an-app-leaves-by-export-and-returns-by-import.md) and [ADR-0018](0018-s3-holds-the-confirmed-sqlite-history.md).

[ADR-0008](0008-an-app-leaves-by-export-and-returns-by-import.md) defines scheduled installation copies as one cut of the entire `KONAE_DATA_DIR`. That works cleanly for local-disk installations with a modest number of apps, but creates hard scaling ceilings as the number of apps grows:

- **Reader ceiling around ~127 apps.** Pinning a global cut holds up to four WAL snapshot readers per app against the default `KONAE_COPY_READERS` limit of 512.
- **Global writer pause and timeout.** Taking one monolithic cut pauses writers across the entire installation (1.85 s staging budget) while walking `apps/*`, and materializes all SQLite files via sequential `VACUUM INTO` under a single 60 s timeout.
- **Manifest and bandwidth bottlenecks.** The whole installation shares one 4 MiB manifest cap (`MAX_MANIFEST_BYTES`), requires local staging space equal to the entire installation, and re-reads/decrypts referenced objects through the Kernel process on every copy.

When `KONAE_STORAGE_*` is enabled, confirmed SQLite snapshots, WAL segments, published sources, and file blobs already live as immutable encrypted objects in S3. Re-reading them through the Kernel's local disk just to copy them back into the same bucket duplicates work and turns every app into a failure domain for every other app's backup.

## Implemented recovery contract

- A copy enumerates enrolled apps from the installation catalog. It captures the four authenticated database heads under an app barrier, then verifies their referenced objects after releasing that barrier. A dormant app needs no running writer or local SQLite image. The copy must also account for the app cut, files and published and draft sources.
- A configured v3 target publishes a combined point and split streams for apps and the installation. App points remain reserved until the signed installation manifest records their exact IDs in `.konae/copy-v3-app-points.json`. A failed child prevents the split parent from completing. Successful sibling points remain usable. Retention protects child points referenced by retained parents.
- Full restore validates the selected combined point when present. If it is absent, a split restore requires every named child. Only older manifests without the mapping use the most recent eligible child at or before the installation cut. A corrupt combined point must fail verification.
- [Single-app restore](../operate.md#restore-one-app-from-a-split-v3-copy) is an offline operation. Select an installation point, verify a safety copy, check the selected app and file inventory, apply revocations and invalidate the affected sessions. The recovery journal allows restart after an interrupted swap. Sibling apps keep their data.
- The [export boundary and revocation rules](0008-an-app-leaves-by-export-and-returns-by-import.md) still apply. The private SQLite cache is excluded from historical copies.

## Proposed scaling work

The current publisher still stages data, verifies reused objects and writes a combined point. Removing that shared work requires evidence for both restore formats. Measure bytes read through the Kernel and the time writers wait before claiming that copy cost tracks only changed apps.

- Compare authenticated content references before transferring unchanged objects. Verify the source, destination and encryption context of any server-side copy before relying on it.
- Schedule independent app copies with bounded concurrency, retention and retries. Keep a recoverable installation point even when newer child points exist.
- Measure local snapshot reader limits separately. Disk-only installations still need local snapshots. A file-only S3 bucket does not provide confirmed SQLite histories.

## Rejected options

- **Raising `KONAE_COPY_READERS`, the 1.85 s pause, the 60 s timeout, and the 4 MiB manifest limit.** Pushes the failure threshold from ~127 apps to a few hundred while keeping linear latency, local disk amplification, and global blast radius.
- **Relying solely on the live S3 WAL log without historical copies.** The live WAL log compacts and prunes for fast cold opens and bounded storage; historical copies provide an isolated retention boundary and separate copy prefix/bucket for accidental deletion or operator rewind.
- **Requiring cross-app transactional consistency across a full installation restore.** Konae apps already have independent confirmation records with no cross-app transactions ([ADR-0018](0018-s3-holds-the-confirmed-sqlite-history.md)). An installation manifest identifies the complete points it captured for its apps.

## Consequences

A signed installation point identifies the app histories needed to recover it even if the apps have since gone to sleep or lost their local cache. Keep earlier historical formats readable during rollout. The proposed independent scheduler, provider-side copying and capacity targets still need [recovery and performance evidence](../plans/evidencia-apps-durables.md).

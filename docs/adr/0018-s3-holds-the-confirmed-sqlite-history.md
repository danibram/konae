# S3 confirms SQLite writes and lets idle apps close

Status: accepted for single-node storage.

A scheduled copy can predate an acknowledged write. With `KONAE_STORAGE_*` the Kernel keeps each database's confirmed history in S3 and runs SQLite locally. An installed app can stay closed until a request or job needs it. Keeping four writers alive per app would make idle traffic grow with the catalog.

## Decision

### Authoritative WAL history and conditional head

The installation keeps internal records in `konae.sqlite`. Each app keeps separate business, identity, Usage and secrets databases. Each protected database has one writer and an authenticated S3 head with its owner, fencing epoch, revision, lease deadline, snapshot, WAL tail and committed sequence. There is no cross-app transaction.

1. The writer validates complete SQLite WAL commits and uploads encrypted, immutable segments. Storing only changed pages avoids uploading the entire database per commit.
2. It publishes the references and renewed deadline together with `If-Match` on the last head ETag. Creation uses `If-None-Match: *`. A separate app lease would leave a gap between checking ownership and publishing data.
3. The Kernel acknowledges the write only after confirmation. An ambiguous response requires a read-back matching the exact proposed head. If the result stays unknown, the writer stops admitting writes.

Up to eight eligible queued SQL mutations can share a publication. Actions with Signals, notices, document issue or `subscribe` stay separate. Segments split at 64 MiB on commit boundaries. Online snapshots rotate after roughly 32 MiB of WAL or five minutes of writes.

The Kernel reuses bounded SQLite connections and prepared statements. It attaches the WAL commit fence per transaction. Synchronous durability hooks require a multithread runtime or a blocking thread.

### Claim each database head on write

A read can recover a confirmed app image without claiming it. A writer claims an available head and advances its epoch. Shared read guards keep readers from seeing local changes awaiting confirmation.

| Policy | App databases under `KONAE_STORAGE_*` | Installation database and legacy `KONAE_DURABILITY_*` |
| --- | --- | --- |
| Startup | Only the same stable identity holding the exclusive volume lock may reclaim a live head. A replacement volume waits for release or expiry. | `HeadClaim::Startup` can take over immediately by conditional write. Offline `WhenFree` claims refuse active leases. |
| Renewal | No heartbeat while idle. Long writes and snapshots can renew. The next writer checks that the confirmed state still matches before reclaiming an expired head. | Workers renew near half-life. The default lease lasts 15 seconds. |
| Reads | Concurrent reads share verification for `KONAE_STORAGE_REVALIDATE_SECONDS`, five seconds by default. A changed app cut invalidates the image even at the same WAL sequence. A failed check when due refuses the read. | Reads can skip the head request while a valid lease has more than two seconds left. |

A check on every read would add network round trips to each query. The verification window bounds how long readers can use an older image. For renewing writers, an outage through expiry suspends service with HTTP 503. They can reclaim an unchanged head conditionally. A replacement head stops the old writer permanently. See [Writer leases in S3](../operate.md#writer-leases-in-s3).

### Open apps on demand

Startup recovers the installation database, configuration and routing catalog. On a verified restart it defers source downloads for installed publications until needed. Bootstrap, migrations, unresolved publications, imports and due work can require individual opens. Otherwise the first dynamic request, runtime MCP call, owner operation, upload or scheduled job opens the app. A [public asset from a stored build](#recover-the-published-build) can bypass this step. Concurrent callers share one open. A failed recovery leaves that app unavailable with HTTP 503.

The catalog holds routes, revision, app cut, schedules, cron declarations, next wake and deletion state. The Kernel stages catalog changes before publication and reconciles them against the confirmed cut after a crash. It reserves a wake before confirming queued work in an app. Restart reconciles incomplete reservations. The app's rows determine what runs.

Deletion records a tombstone before draining work and removing routes or data. An in-flight open checks the tombstone before installing handles. Restart resumes interrupted cleanup.

### Idle close and verified reuse

A shared sweep closes idle connections and Function resources after `KONAE_APP_IDLE_SECONDS`, 60 seconds by default. Zero disables the sweep. Disk-only installations keep their authoritative files, including when a bucket stores uploads or copies.

On clean close the Kernel drains Usage, releases connections and conditionally releases owned heads. Only a confirmed close can produce an authenticated receipt binding a closed image's size and SHA-256 to its bucket, database and confirmed history. Checkpointing consolidates confirmed commits. A receipt grants no ownership or extra read time.

Every wake requires the current authenticated head for each database. A missing or unreadable head blocks opening. If the snapshot and exact tail at the recorded sequence match, recovery can reuse the verified image and replay a contiguous WAL suffix in private staging. A missing or invalid receipt, changed snapshot or divergent chain requires full reconstruction. The Kernel checks SQLite integrity and rechecks the head before serving. It installs the verified staging image by rename. It also checks the installed publication, permissions, schema and artifact digests.

The Kernel checks the working folder against the confirmed file sizes and hashes. Rewriting `deployment.json` with different whitespace alone would invalidate that check. Startup uses the same serialization as publication. The [upload inventory](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md#storage-and-failure-order) lets the Kernel check the index without downloading the uploads.

On a matching installation restart the Kernel returns the previous closed database to the bounded cache. After a crash that image can supply a verified WAL prefix. The newer ownership epoch prevents the old receipt from preserving sessions.

At shutdown the Kernel copies the closed installation database into the same cache after draining the apps. The installation and app receipts carry a shared random identifier. Only an authenticated receipt matching the entire released S3 head before takeover can pass this identifier to the next process. Otherwise the Kernel generates a new identifier. An app session survives restart only when the identity receipt also matches its released head and carries the same identifier. This excludes apps that slept through a crash and a later clean shutdown.

The cache rebuilds its index at startup, removes checked-out images and evicts the least recently used closed images first. `KONAE_STORAGE_CACHE_BYTES` covers cached installation and app images and their receipts. It defaults to 20 GiB. Zero retains none. The [free-space target](../operate.md#check-storage-pressure) can trigger earlier eviction. Active databases, WAL, working folders, builds, quarantine and staging use space outside this limit.

### Recovery after disk loss

Enrollment records a pending marker before the first head. An enrolled directory refuses silent fallback to local storage. Startup verifies confirmed configuration. Draft and published sources have separate immutable objects. A recovery point can restore the databases before the published build is ready.

An ordinary wake preserves sessions. Crash recovery retires uncertain external deliveries. S3 confirmation cannot prove that a mail or HTTP provider accepted a request. [Historical restore](0021-historical-copies-run-per-app-in-object-storage.md) has its own credential rules.

### Recover the published build

A source revision alone cannot reproduce the exact bytes an owner reviewed. For apps selected by [`KONAE_STORAGE_PUBLISHED_BUILDS`](../operate.md#keep-exact-published-artifacts-in-installation-storage), the writer records the verified web manifest and artifact digests in the app cut. A later cut retains an existing reference even if the operator removes the app from the list. Older points gain no artifacts from a configuration change.

The Kernel can reinstall missing artifacts from that reference on demand. A request for an eligible public asset on the primary hostname can read the manifest and object while SQLite stays closed. Private files still require the app's access checks.

If neither a valid local build nor stored artifacts are available, the app waits for an [operator rebuild](../operate.md#rebuild-a-recovered-publication). Rebuilding checks the published source version and Function declarations and records new artifact hashes. It leaves the draft and rows intact.

## Consequences

The catalog still costs startup time, but dormant app heads need no periodic requests. A cold open depends on S3 even with a valid local image. The [verification record](../plans/evidencia-apps-durables.md) distinguishes local tests from provider measurements. See [installation storage](../operate.md#installation-storage-in-s3) and [legacy app recovery](../app-recovery.md) for configuration and migration.

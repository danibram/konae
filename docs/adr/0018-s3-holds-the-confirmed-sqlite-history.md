# S3 confirms SQLite writes and lets idle apps close

Status: accepted for single-node storage. The experimental [disk-async mode](0025-serve-from-disk-and-replicate-to-s3.md) confirms writes on disk instead.

A scheduled copy can predate an acknowledged write. With `KONAE_STORAGE_*` the Kernel keeps each database's confirmed history in S3 and runs SQLite locally. An installed app can stay closed until a request or job needs it. Keeping four writers alive per app would make idle traffic grow with the catalog.

## Decision

### Authoritative WAL history and conditional head

```mermaid
sequenceDiagram
  participant L as SQLite
  participant K as Kernel
  participant S as S3
  K->>L: Commit the change
  L-->>K: Committed WAL pages
  opt Earlier WAL pages fill a segment
    K->>S: Store the sealed segment
  end
  K->>S: Conditional head update with the WAL tail
  alt S3 confirms
    S-->>K: New head
  else Reply lost
    K->>S: Read back the head
    S-->>K: Current head
  end
```

The head identifies the snapshot and log segments that make up the confirmed database. The Kernel can report success when S3 accepts the new head or a read proves that S3 stored it. If the result stays uncertain, check the app before repeating the operation.

The installation keeps internal records in `konae.sqlite`. Each app keeps separate business, identity, Usage and secrets databases. Each protected database has one writer and an authenticated S3 head with its owner, fencing epoch, revision, lease deadline, snapshot, WAL tail and committed sequence. There is no cross-app transaction.

1. The writer validates complete SQLite WAL commits and appends their pages in order. Storing only changed pages avoids uploading the entire database per commit.
2. It publishes the WAL tail, segment references and renewed deadline together with `If-Match` on the last head ETag. Creation uses `If-None-Match: *`. A separate app lease would leave a gap between checking ownership and publishing data.
3. The Kernel acknowledges the write only after confirmation. An ambiguous response requires a read-back matching the exact proposed head. If the result stays unknown, the writer stops admitting writes.

Up to eight eligible queued SQL mutations can share a publication. Actions with Signals, notices, document issue or `subscribe` stay separate. A segment holds at most 64 MiB and ends on a commit boundary. Online snapshots rotate after 32 MiB of WAL or 64 segments. A new snapshot uploads only the blocks that differ from the current one. A release stores up to eight of its changed files at a time and confirms the app only after all of them.

Under installation storage, the Kernel pins a read-only SQLite transaction before the first mutation in a group. While S3 confirms the group, a Server Action query can read that earlier state if the app revision, visibility and verification window still match. The Kernel checks the data and identity stores before sending the response. Search and queries without a usable snapshot wait for the app lock. When confirmation ends, the Kernel closes the snapshot before recovery or the next batch can use the database. A query interrupted by that close retries under the app lock.

An account must see its own save. If it has one queued or awaiting confirmation, the next Server Action query from its page waits for the latest one and then reads under the app lock. Functions, app MCP and HTTP routes read under the app lock without that wait, so they can still miss a save queued behind another account's group. The Kernel cannot tell anonymous visitors apart, so their queries take turns at the app lock while any anonymous save is pending. Uploads, Functions and mutations with Signals or notices wait for the lock outside the group. While one of them waits, every query takes its turn behind it.

The Kernel opens a SQLite connection for each action, or group of queued mutations, on a protected app's business database. It can reuse a verified identity connection. It attaches the WAL commit fence per transaction. Synchronous durability hooks require a multithread runtime or a blocking thread.

### Keep the active WAL tail in the head

For an app's business database under installation storage, every commit ends in the encrypted head. The conditional PUT publishes all its pages together. Closing an app leaves the tail in place. The installation database, auxiliary stores and legacy single-app storage keep their existing publication rules.

A write sends one PUT when the new pages fit in the active tail, even after its lease expires. It starts immediately. [The latency trials](../plans/evidence/confirmed-writes-2026-12-27.md) measured the cost of the second round trip and of waiting for more requests.

The writer extends the tail while its encoded segment fits in 128 KiB and compresses to at most 16 KiB with Zstandard. When the next commit would cross a limit, the writer seals the earlier segment under its reserved immutable key. If the incoming segment alone exceeds a limit, S3 holds its prefix under a separate key and the head contains its final 12 KiB, compressed. Recovery checks the prefix and the entire segment against their digests before replay. A cached image ending inside an extended tail must match the earlier commits and their predecessor before the Kernel applies the remaining commits.

If the transfer is still running halfway through a lease, the writer renews the last confirmed head. It publishes the new pages with the latest ETag only after all segments are durable. A takeover stops the old writer.

Version 2 of the head identifies the embedded tail on either bucket layout. The reader accepts version 1, so upgrading needs no conversion. [Copies](0021-historical-copies-run-per-app-in-object-storage.md#capture-a-complete-point) and [restore points](0028-a-restore-point-names-what-the-bucket-already-holds.md#the-sweep) keep their existing references to complete immutable segments.

### Claim each database head on write

A read can recover a confirmed app image without claiming it. A writer claims an available head and advances its epoch. Shared read guards keep readers from seeing local changes awaiting confirmation.

| Policy | App databases under `KONAE_STORAGE_*` | Installation database and legacy `KONAE_DURABILITY_*` |
| --- | --- | --- |
| Startup | Only the same stable identity holding the exclusive volume lock may reclaim a live head. A replacement volume waits for release or expiry. | `HeadClaim::Startup` can take over immediately by conditional write. Offline `WhenFree` claims refuse active leases. |
| Renewal | No heartbeat while idle. Long writes and snapshots can renew. The next writer reclaims an expired head with `If-Match` on the last confirmed ETag. | The installation renews on write and during snapshot work. Offline commands and legacy writers renew near half-life. |
| Reads | Concurrent reads share verification for `KONAE_STORAGE_REVALIDATE_SECONDS`, five seconds by default. A changed app cut invalidates the image even at the same WAL sequence. A failed check when due refuses the read. | Installation reads reuse the verified head for the same window, even after the lease expires. The next check compares the exact head and ETag. Legacy readers check within the two-second margin. |

If the installation's read window expires during publication, concurrent requests can [check the last confirmed head together](../../tests/smoke/durable-demand.py) while the writer waits for S3. Only an exact match of the head and ETag during the same publication can refresh the window. A failed GET refuses the request. If the head differs or publication finishes during the GET, the writer resolves the check. The check grants no access to unconfirmed SQLite rows and never renews the writer lease.

A small commit to an app's business database can claim an expired lease with its own head PUT. The PUT publishes the pages, the next epoch and the new deadline together. The transaction runs in SQLite without a lease, and nobody can read its rows before S3 confirms them. If another writer claimed the head meanwhile, `If-Match` refuses the PUT and the old writer stops. A commit that uploads a segment claims the lease first. If the writer stalls after the upload, the lease expires before a [sweep](0028-a-restore-point-names-what-the-bucket-already-holds.md#the-sweep) can delete the unnamed segment, and the writer refuses to publish it. A commit with an app cut and the first claim of a recovered image also claim first. A mutation that changes no row publishes nothing, so its result can be as old as a read's.

On an app's hostname or custom domain, the Kernel starts to check the app heads while it checks the installation head. It finds the app in memory without waiting for a lock, and the catalog still decides the route. Each database runs one early check per read window and gives it a quarter of the head timeout. No request receives its result. The request's own check runs next and decides, so a lost early check can delay a request but never refuse it. A path address has no early check, because the Kernel resolves the app after it checks the installation.

A check on every read would add network round trips to each query. The verification window bounds how long readers can use an older image. A read response in the final 350 ms of a cached window can queue one early head check. The worker cancels that check at the old deadline or when foreground work arrives. Only a matching head starts a new window, measured from the start of the check. A full queue or a transient error leaves the previous deadline in place. Sleeping apps schedule no checks. For renewing writers, an outage through expiry suspends service with HTTP 503. They can reclaim an unchanged head conditionally. A replacement head stops the old writer permanently. See [Writer leases in S3](../operate.md#writer-leases-in-s3).

### Resolve an uncertain SQLite commit

An ordinary single-store publication under `KONAE_STORAGE_*` can recover in the same process. The worker denies access until the transaction guard exits. A failed immutable upload leaves the previous confirmed prefix intact. A failed head PUT leaves two possible outcomes. The worker checks for its exact proposal or the previous head with the original ETag. In the latter case a conditional replacement competes against a late PUT. The worker remembers both revisions until it observes a winner. It never uses startup takeover to resolve a publication.

A publication that carries files changes the app folder as well as SQLite. If S3 does not confirm it, the Kernel closes the app. The next request reopens the folder and the databases from the confirmed history.

The worker reconstructs the authenticated snapshot and WAL in a temporary file. Under exclusive access it copies the pages through SQLite, resets the WAL and verifies ownership again. Idle SQLite connections retain their inode. The local schema cookie can change during the copy. A clean close authenticates the resulting local bytes separately from the remote history. The worker never replays SQL. A conflicting head, abandoned transaction or ambiguous change to the app cut stays fenced until the app closes and reopens from S3. An uncertain commit across attached databases restores each one to its own confirmed history.

See the [database lifecycle and remaining work](../plans/durable-database.md).

### Open apps on demand

Startup recovers the installation database, configuration and routing catalog. On a verified restart it defers source downloads for installed publications until needed. Bootstrap, migrations, unresolved publications, imports and due work can require individual opens. Otherwise the first dynamic request, runtime MCP call, owner operation, upload or scheduled job opens the app. A [public asset from a stored build](#recover-the-published-build) can bypass this step. Concurrent callers share one open. A failed recovery leaves that app unavailable with HTTP 503.

The catalog holds routes, revision, app cut, schedules, cron declarations, next wake and deletion state. The Kernel stages catalog changes before publication and reconciles them against the confirmed cut after a crash. It reserves a wake before confirming queued work in an app. Restart reconciles incomplete reservations. The app's rows determine what runs.

The [mail worker](0012-email-leaves-through-one-queue-to-addresses-the-app-has-proved.md#waking-the-worker) opens a sleeping app when its retry or receipt falls due. An explicit [background grant](0029-background-work-for-an-app-account.md) also lets the Kernel open the app to check for work. Those checks can keep the app resident even without visitors.

Deletion records a tombstone before draining work and removing routes or data. An in-flight open checks the tombstone before installing handles. Restart resumes interrupted cleanup.

### Idle close and verified reuse

The idle sweep closes connections and Function resources. Disk-only installations keep their authoritative files. With installation storage, the Kernel drains Usage, releases owned heads and checkpoints confirmed commits. Only a confirmed close can produce an authenticated receipt binding the image size and SHA-256 to its bucket, database and history. If an older reader keeps the WAL open after a confirmed close, SQLite copies its latest committed pages into a separate image. The reader keeps its original files. A nonempty rollback journal still prevents caching. The receipt grants no ownership or extra read time.

| On opening | What the Kernel can reuse |
| --- | --- |
| Missing or unreadable S3 head | Nothing. The database stays unavailable. |
| Verified image with the same snapshot and exact tail at the recorded sequence | Reuse the image and replay any contiguous WAL suffix in private staging. |
| Invalid image or receipt, different snapshot or divergent chain | Reconstruct the database from its confirmed history. |
| Matching publication, permissions, schema and artifact hashes | Keep the installed folder. Publication and recovery serialize the same deployment record. The [file index](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md#storage-and-failure-order) can be checked independently of upload bytes. |

The SQLite receipt governs database replay. The current authenticated app cut governs reuse of the installed folder. All three auxiliary stores must have confirmed heads before the Kernel can reuse the folder. Otherwise recovery needs the seeds from the cut. New cuts exclude temporary source generations. Opening an older publication ignores those generations while a full restore still verifies the complete inventory.

When the folder differs, recovery can read the published source object once. It accepts a file only if its size and SHA-256 match the cut and retrieves the remaining files from their recorded blocks. This keeps the cut authoritative even if a publication stopped before the catalog update.

The Kernel checks SQLite integrity, rechecks the head and installs the staging image by rename. Only closed images and receipts count toward the [cache budget](../operate.md#installation-storage-in-s3). Checkout removes an entry from the eviction index. The Kernel rebuilds the index on startup and evicts the oldest closed images first under [disk pressure](../operate.md#check-storage-pressure).

Idle close preserves sessions. At shutdown the Kernel drains apps and caches the closed installation database last. App and installation receipts share a random identifier. The next process inherits it only if the installation receipt matches the entire released head before takeover. An app session also needs a matching identity receipt with that identifier. After a crash the old image can still supply a WAL prefix, but the new identifier prevents a later clean shutdown from reviving an old session.

### Recovery after disk loss

Enrollment records a pending marker before the first head. An enrolled directory requires its original bucket. Startup verifies configuration and keeps draft and published sources separate. Recovery retires uncertain external deliveries after a crash because a database commit cannot prove a provider accepted a request. [Historical restore](0021-historical-copies-run-per-app-in-object-storage.md) has its own credential rules.

### Recover the published build

Recompiling the same sources can change the bytes an owner reviewed. With [one folder per app](0027-each-app-has-one-folder-in-the-bucket.md), the Kernel keeps every published build. On layout 1 the operator [selects the apps](../operate.md#keep-exact-published-artifacts-in-installation-storage). In both cases the writer records the verified web manifest and artifact digests in the app cut. An eligible public asset on the primary hostname can keep SQLite closed. A dynamic request verifies the static digest against the authenticated cut and loads the server bundle when required. For an absent local build, the serving path checks the catalog before and after the asset read. Export assembles all files in a temporary directory so the resulting folder runs without installation storage.

Without a usable local or stored build, the app waits for an [operator rebuild](../operate.md#rebuild-a-recovered-publication). Rebuilding checks the published source version and Function declarations and records new artifact hashes. It leaves the draft and rows intact.

## Consequences

The catalog still costs startup time, but dormant app heads need no periodic requests. A cold open depends on S3 even with a valid local image. The [verification record](../plans/evidencia-apps-durables.md) distinguishes local tests from provider measurements. See [installation storage](../operate.md#installation-storage-in-s3) and [legacy app recovery](../app-recovery.md) for configuration and migration.

# Apps open on demand and claim each database head on write

Status: accepted for single-node app storage, 2026-12-12. Amends [ADR-0018](0018-s3-holds-the-confirmed-sqlite-history.md).

An installation can contain many more apps than receive traffic. Keeping four writers and four renewal loops per installed app made idle cost grow with the size of the catalog. The Kernel can keep enough information to route a request or find a due job while closing that app's SQLite connections. The portable app format, account authority and row checks stay the same.

## Decision

### Catalog-based startup and on-demand opening

- Under `KONAE_STORAGE_*`, ordinary startup recovers `konae.sqlite`, installation configuration and routing metadata. A populated catalog allows inactive apps to stay closed. Bootstrap, catalog migration, unresolved publications, imports and due work can require individual opens. Source materialization still runs at startup.
- An app opens lazily on the first HTTP request, runtime MCP call, scheduled run, cron tick, FTPS upload, or owner tool targeting that app. Concurrent callers for the same cold app coalesce behind one single-flight open.
- A recovery failure in one app isolates that app as unavailable (HTTP 503 with operator diagnostics) without affecting startup or other apps.
- A recovered build must match the published artifact digests before serving. Keep unique verified builds outside the SQLite cache. If artifacts are missing, follow [the rebuild procedure](../operate.md#rebuild-a-recovered-publication).

### Claim each database head on write

Each database retains its own S3 head with owner, epoch, revision, expiry
and references to confirmed data. Read-only recovery materializes the
confirmed image and checks the head without claiming ownership. A writer
claims an available head before admitting a write. Publication uploads
immutable objects first, then publishes their references and extends the
deadline with one `PUT If-Match` on the head. A separate app lease would
leave a gap between checking ownership and publishing the database head.

An ambiguous response requires a read-back of the complete proposed head.
If the outcome remains unknown, fence the writer before admitting another
write. Only a process holding the exclusive volume lock may reclaim a live
head from the same stable node identity. A replacement volume waits for
foreign leases to expire or be released. Each claim advances the epoch.
The installation database retains its own recovery and coordination policy.

App databases have no periodic renewal. Long writes and snapshots can
renew their own lease while active. Shutdown drains admitted work before
releasing owned heads with conditional writes.

### Read freshness

Revalidate the head of each database in use. Concurrent reads share the
result for the configured window, five seconds by default. A change
to the app cut invalidates the generation even when the WAL sequence is the
same. Recover before serving the new generation. If verification is due
and S3 is unavailable, fail the protected read.

### Routing and pending work

Store published routes, revision and app-cut reference, schedule and cron
declarations, deletion state and the next wake time in the installation
catalog. Stage catalog changes before publishing and reconcile them against
the confirmed cut after a crash. Reserve a durable wake in the catalog
before confirming a queued row in an app database. Reconcile incomplete
reservations on restart. The app's rows determine what work runs.

Delay Usage counters and timings within each generation. Confirm Signals,
schedule and cron state synchronously. Record a schedule slot alongside
its business mutation, then reconcile the Usage cursor from that receipt.
Claim each cron slot before executing the function.

### Idle close and the disk cache

- The Kernel closes idle resources after `KONAE_APP_IDLE_SECONDS` (default 60 s, 0 disables the sweep). A shared timer examines only resident stores, pooled connections and function resources. In local mode the app folder remains authoritative. With installation storage the confirmed S3 history is authoritative.
- A clean close drains Usage, releases connections and owned leases and moves each eligible SQLite image into a private cache. Its authenticated receipt binds the checksum and confirmed history to its bucket and database. A failed or uncertain close cannot create a receipt. The installation database and disk-only apps are excluded.
- `KONAE_STORAGE_CACHE_BYTES` defaults to 20 GiB across idle SQLite images and receipts. Zero retains none. Checkout removes a database from the index before recovery. Closing returns it as the most recently used entry. Only these closed images participate in size-based removal. Rebuild the index once on startup.
- Each wake requires authenticated S3 heads. Reuse an intact image at the same snapshot and tail, or replay only the suffix that links to its exact tail. Fall back to the full confirmed history on a miss, tampering, snapshot change or divergence. Verify the resulting image and head before admission. Revalidate installed files, permissions, schema and artifacts before reusing an unchanged publication on an ordinary wake. Each auxiliary store still recovers independently.
- Before deleting an app (`project_delete`), persist a catalog tombstone. A queued open checks it before installing handles. Drain and unregister the app, and resume any interrupted cleanup on restart.

The limit counts closed images and receipts across all apps. It excludes active databases, WAL files, builds, uploads, staging and quarantine. It does not reserve free space. A local-only installation keeps its original files, even if a separate bucket stores uploads or backups.

### Runtime connection path

- Synchronous SQLite durability hooks use the multithread runtime or an existing blocking thread. The bridge refuses to block a single-thread runtime.
- Protected SQLite databases reuse bounded pooled connections and prepared-statement caches (`STATEMENT_CACHE`), attaching and detaching the WAL commit fence cleanly per transaction instead of opening and closing SQLite from scratch on every request.

## Rejected options

- **Keeping four continuous heartbeats per app with a longer lease (e.g. 300 s).** Still grows linearly with $N$, wastes S3 requests on dormant apps, leaks handles on delete, and leaves startup sequential and brittle.
- **One global installation lease.** Couples every app's ownership to one node and prevents independent handoff ([ADR-0022](0022-control-plane-and-sharded-kernel-nodes.md)).
- **Merging all four app databases into one SQLite file.** Simplifies leasing but mixes app rows, identity credentials, signing secrets, and Usage telemetry into one file, complicating export stripping (sessions, secrets) and write contention between page-view telemetry and business transactions.
- **Verifying S3 on every read.** Eliminates `revalidate_ms` staleness at the cost of adding an S3 round trip to every query, which [ADR-0018](0018-s3-holds-the-confirmed-sqlite-history.md) already rejected.

## Consequences

App heads receive no traffic solely because the app is installed. The
installation still spends time reading catalog metadata and running due work.
An ordinary cache reopen preserves sessions. Crash recovery and historical
restore retire credentials and uncertain work within the affected scope.

Only recoverable SQLite images in the private cache are eligible for automatic removal. Whole app folders and unique builds are outside this policy. Verify both single-app and installation restores on an empty test volume before expanding cleanup. Confirm the deletion marker before removing routes or data and check it again before installing the handles of an in-flight open.

The [verification record](../plans/evidencia-apps-durables.md) distinguishes local tests from provider and capacity measurements. Choosing this lifecycle does not establish a maximum app count or a cold-open latency guarantee.

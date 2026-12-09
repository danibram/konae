# 0021. S3 holds the confirmed SQLite history

Status: accepted and implemented. Updated on 2026-12-09. A read with a fresh local lease does not fetch the S3 head. S3 storage remains an opt-in installation capability.

## Context

Konae executes SQLite on the Kernel's disk. A scheduled copy captures an installation at a point in time. The operator can restore that point on another machine. For a database that needs to survive the loss of its disk without losing an acknowledged write, the interval between those copies is too long.

Actions commit rows and their queued effects in one SQLite transaction. Functions can commit through a separate transaction path. The owner's database tools, schema changes and app imports can also write or replace the database. The durability rule must cover each of those paths. The app folder still establishes the app's accounts, permissions and published revision. [App folders and copies](./0008-an-app-leaves-by-export-and-returns-by-import.md)

## Decision

A protected database has one writer and one authoritative head in S3. SQLite runs locally. The Kernel acknowledges a mutation after S3 publishes the last WAL commit it includes. An acknowledged commit survives the loss of the local volume as long as its repository survives. If a response is lost after publication, the commit is still part of the durable history. A separate idempotency key would be needed for clients to retry arbitrary semantic operations exactly once.

A full SQLite file per commit would give the same acknowledgement guarantee with a simpler replay. It would put the size of the database on every write. We use a full snapshot followed by immutable segments of changed SQLite pages. Each segment carries complete commits and records the final page count of each commit. A long-lived writer keeps SQLite from resetting the WAL before it captures those pages. It validates the WAL header, frame salts, cumulative checksums and commit boundaries against SQLite's format. A segment records the page bytes independently of the SQLite WAL file's salts and checksums. That lets recovery apply segments after any snapshot even if the local WAL has since been reset. [SQLite WAL format](https://www.sqlite.org/fileformat2.html#the_write_ahead_log)

### Ownership and publication

The repository has a versioned head record containing an owner ID, a monotonically increasing fencing epoch, a lease deadline, the latest snapshot, the last segment and the last committed sequence. An immutable segment names its predecessor and its sequence range. It carries a digest, its page size and the database identity. Immutable snapshot and segment names include a content identity or a unique publication ID. A failed write can leave an unreferenced object. Recovery follows only the chain named by the head.

Claiming an empty repository uses `If-None-Match: *`. Takeover, renewal, commit publication and snapshot publication replace the **same head object** with `If-Match` using the ETag the writer last observed. The ownership epoch advances on takeover. The head revision changes on every replacement. A former owner may finish uploading an object it had started, but its old ETag can no longer publish it. A writer stops accepting work when it loses the lease or cannot renew it before its local deadline. AWS S3 evaluates the condition against the current object and rejects conflicting writes. A compatible backend must pass the same checks in CI. [S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html)

The Kernel serializes commit publication for each protected database. It writes locally, captures the complete commits, uploads their encrypted segment and replaces the head. Readers and workers observe the published state. Mutations, notifications and other effects wait for publication. If a request fails while replacing the head, the writer reads it back and checks the owner, revision and segment chain before deciding whether the write landed. If it cannot resolve the result, it stops serving the protected state until recovery. A second writer cannot take over by opening the old disk.

The writer can group up to eight already waiting SQL Server Actions for the same protected app. Each Action has its own SQLite transaction and result. The first request starts as soon as the writer is available. The group excludes Actions with a Signal, notification, document issue or subscription. The writer splits encoded WAL at commit boundaries to keep each segment within 64 MiB and releases each success only after the head confirms that commit. If publication stops between segments, recovery follows the head through its last confirmed commit. [How protected writes are confirmed](../operate.md#how-protected-writes-are-confirmed)

### Readers and file blocks

Server Action queries through `actions_invoke` and eligible GET Functions read SQLite on the Kernel's disk. A shared guard keeps those reads away from SQLite transactions that can commit before S3 confirms them. Ownership changes only by operator action. A read is served while the local lease is not lost, not uncertain, and more than two seconds remain before its deadline. That path does not read the S3 head. The writer renews the lease with a conditional PUT once half of it has passed. The local deadline then stays at least 7.5 seconds away, above the two second read margin. If two Kernels run by mistake, the old one stops serving at its next renewal or write, about 8 seconds later, half the lease. Until then it can serve stale reads. It can never publish over the new writer, because every head replacement is conditional on its etag. When the local lease is inside the two second margin, lost, or uncertain, the Kernel reads the head and checks its owner, epoch, revision, and ETag. Responses already queued when that check starts may share it. A response that becomes ready during the check waits for a new one. If the head cannot be verified, the Kernel refuses the response.

An internal write waits for its exclusive SQLite guard before entering the durable writer queue. A reader holding the shared guard can therefore ask the writer to verify its response and finish before the write starts.

A POST Function can look up an idempotency receipt under that same local read guard. The Kernel checks the lease before returning a replay or conflict, and reads the head only when the lease is inside the two second margin, lost, or uncertain. If the lookup misses, the write transaction checks the writer lease when it opens, then looks for the receipt again while holding the write guard. The Kernel confirms the WAL and checks the lease again before returning the result.

When the Kernel prepares an app cut, it authenticates the manifest from the last confirmed head. An indexed file with the same ID, size, and SHA-256 can keep its immutable block references. The Kernel can also reuse a block whose SHA-256 matches a block in that manifest. It stores new blocks before publishing the next manifest and its index under the same conditional head update. The new index determines which files remain in the cut. Recovery still verifies the referenced blocks before opening the app.

### Startup and snapshots

Process startup claims the head even when the previous lease has not expired. It advances the epoch and replaces the head with If-Match on the etag it read, then starts renewing. When that lease was still valid, startup logs one line naming the store and the old deadline. A takeover inside the running process, and an offline command, still refuse while the previous lease has not expired. Stopping a Kernel does not release the lease in S3. Startup then downloads the named snapshot and follows the chain after its sequence. It checks database identity, page size, digest, sequence continuity and complete commits. It applies the pages to a temporary database, runs SQLite integrity checks and installs the database by renaming it on the same volume. It opens the app to traffic after it verifies that it still holds the same epoch. Startup with a surviving disk uses the same remote frontier as startup with an empty disk. An incompatible local file can be quarantined for diagnosis.

Start with a soft snapshot threshold of 32 MiB of confirmed WAL or five minutes of write activity. Take a consistent online snapshot at a confirmed sequence. Upload it first, then replace the head under the current lease. Keep the old chain until the new head is durable and any recovery that pinned the old head has expired. A failed snapshot leaves the previous recovery path available. Record snapshot age, bytes since the snapshot and replay time, then tune the threshold from those measurements. The first implementation downloads the full snapshot in encrypted blocks, with up to four downloads in flight. Page fetch on demand can be designed separately once restore measurements justify it.

Recovery also needs the matching published sources, account and secret metadata, and objects referenced by the rows. Each app has a confirmed package containing its published contract and file inventory, alongside its protected databases. The installation catalog decides which apps may serve. Recovery does not select an older local identity database or policy over confirmed state. Scheduled copies provide historical recovery points for operator mistakes.

### Build and verification

1. Implement versioned WAL capture and replay, the conditional S3 repository and a standalone process that holds the writer lease. Exercise the process against a real S3-compatible endpoint in CI.
2. Route protected database operations through a single Kernel-owned coordinator. Cover Actions, Functions transactions, cron, owner SQL, migrations, and replacements. Hold protected read and effect paths at the durable frontier. Integrate the coordinator and bootstrap with both Kernel binaries before offering a configuration to an operator.
3. In CI, run a stream of writes with unique IDs and record successes outside the writer. Kill it after some successful responses after S3 has stored another segment and before the writer publishes its head. Start a replacement on an empty volume with the same S3 repository. Compare every acknowledged ID, and the complete set of rows, with the published sequence. Assert separately that an uploaded segment whose head replacement failed stays out of recovery.
4. Exercise a paused writer after takeover, head replacement with a lost response, bucket unavailability, a corrupt or missing segment, WAL reset and snapshot rotation. Refuse traffic while the receiver cannot prove its recovery point.

Kernel deployment, health and operator tooling can treat this as active only after the Kernel integration passes the same crash drill through its real HTTP entry points.

## Installation storage

The operator configures one local directory and one optional private bucket. Without installation storage, the directory is authoritative. With `KONAE_STORAGE_*`, S3 holds the confirmed state, uploaded files and scheduled copies. The disk runs SQLite and holds materialized sources and generated builds. This uses the existing recovery engine for Konae as well as its apps.

### One internal database, separate apps

`konae.sqlite` holds owner accounts, projects, conversations, credentials, transfer records, installation mail and App MCP grants. Modules retain their tables and share a transaction when an operation changes several parts of this internal state. Owner authentication can queue its email in that transaction without attaching another database.

Apps retain their folders and their business, identity, usage and secret databases. Each protected database has its own S3 head and confirmation. There is no global transaction across the installation and all apps. Protected connections and attached databases use the same coordinator; an operation that replaces several app stores records enough information to resume before serving the app.

We consolidate the internal databases because their records belong to one installation. Combining every app into the same SQLite would change SQL isolation and folder export without simplifying the operator's configuration. Konae can use the app storage engine without becoming a Capsule or requiring a hosted app to start its owner accounts.

### Sources and publications

Saved drafts and published sources have separate immutable objects and references. The Kernel uploads and reads back an object before committing its reference and revision in `konae.sqlite`. An unreferenced upload may remain after a failed transaction; a confirmed reference must name bytes already stored in S3.

An app publication binds its schema, applied rules, permissions and published sources to the app's confirmed state. Module settings, addresses and other published configuration use that same path. A data import prepares its target separately and records a durable per-app operation before replacing the affected stores. Startup resumes unfinished replacements before allowing traffic. An ambiguous journal write keeps the app paused because the installation head may already name the import. Deletion removes the catalog entries and source references so a surviving local folder cannot revive an app.

When resuming a publication or import, the Kernel reads the referenced source objects before it confirms the catalog. Draft files must match the authenticated app cut. Published files must match the digest in the Installed record. The source objects carry empty directories that the cut may omit.

Publishing builds and copies files. `dist/` and `server/` are generated output and are omitted from new recovery packages. Their absence does not prevent recovering accounts, rows or sources. The app remains unavailable until its published build is reconstructed.

`rebuild --sources-out` extracts the published sources to a separate folder. After a normal build, `rebuild --folder` validates and installs the artifacts without applying schema changes, overwriting rows or activating the saved draft. Rebuilt bundles may differ from the original bundles because editor and CLI package resolution differ. They receive a new artifact version and hashes while retaining the published source contract. Startup can reuse a local build only after checking that contract and its static and Function hashes. Rebuilding does not require publishing another S3 app cut.

Run `rebuild` with the serving process stopped so the command can take the exclusive volume lock. A recovered app using legacy app recovery must supply the matching repository settings and app ID. The command verifies the recovery writer before it installs the build. Start the server again and check the published page, a signed-in Action and private file access before routing traffic. [Rebuild a recovered publication](../operate.md#rebuild-a-recovered-publication)

### Historical copies and interrupted operations

The same bucket holds current state and scheduled historical copies under separate internal prefixes. Recovering the latest head handles disk loss. Restoring a historical copy handles an operator's decision to return to an earlier state.

If the selected installation database names a configuration snapshot, the restore verifies and keeps that reference. A copy can omit the root configuration files while retaining the confirmed configuration in S3.

Historical restore uploads its prepared target, then records the operation in the current `konae.sqlite`. It publishes new versions to the existing heads for the app stores and finally the installation database. The replacement installation image carries the same operation record until every replacement is confirmed. Recovery can therefore resume after losing the local staging directory or after replacing the installation database itself. The process stays offline throughout the operation; this does not add a global transaction to ordinary writes.

The restored catalog excludes apps created after the copy, even if their folders still exist. A startup that completes an interrupted historical restore requires another restart before serving. The target apps must already have S3 repositories. Missing heads are errors, not an instruction to create empty stores.

### Adoption and configuration

Startup migrates the five legacy internal databases into a temporary `konae.sqlite`, checks their schema, rows and integrity, then activates it under the installation lock. It preserves the originals. The shared database does not inherit the 64 MiB limit of a separate app identity database.

Before creating the first S3 head, the Kernel records enrollment as pending. If S3 accepts creation and the response is lost, the marker prevents the next start from reopening the local seed. When startup installs the recovered image, it moves the previous database and its SQLite sidecars into one quarantine directory for inspection. A directory enrolled in S3 refuses local fallback when its storage configuration is missing. Legacy `KONAE_DURABILITY_*` and installation `KONAE_STORAGE_*` cannot be combined. `storage-convert` explicitly converts a legacy installation using its original repository, bucket and encryption secret. It copies configured file bytes and historical copies, verifies their destinations and preserves the originals before activation. Changing environment variable names alone is not a conversion.

The confirmed installation configuration includes `ftp.json`, `mcp-app-clients.json` and the optional `mail-key`. The Kernel replaces these files individually and verifies the result before constructing consumers such as Accounts and FTP. An error stops startup. The next start can materialize the same confirmed configuration again. `storage-config-save` confirms an offline edit. Provider credentials and externally referenced TLS certificate and key files remain operator configuration outside the recoverable directory. The encryption secret must survive independently of that directory.

See [Installation storage in S3](../operate.md#installation-storage-in-s3) for the adoption, conversion, reconstruction and configuration commands. [Legacy app recovery](../app-recovery.md) documents the earlier single-app configuration.

## Verification and limits

On 2026-12-01, eight independent campaigns against real MinIO completed with exit code 0. They used isolated buckets, synthetic data and fixed binary hashes. The campaigns exercised both `konae` and `kernel`; each report records passed and unexecuted cases separately.

The [installation integration script](../../scripts/s3-installation.integration.py) covers these acceptance checks:

- Recover owners, projects, conversations, credentials and sources into an empty directory; reject a second writer; refuse writes during an S3 outage; reconcile a commit whose response was lost without resending the operation.
- Recover two apps, reconstruct from their published sources, restart and verify HTTP login, authorized rows and private file bytes. Deny visitors, other users and sessions from another app. Konae also reads back the unchanged draft through MCP.
- Refuse a failed source upload and preserve the previous revision and bytes after another disk loss.
- Restore historical state after an interruption and another disk loss. Exclude an app added after the copy even when its local folder remains.
- Import sources and then sources, data and a new schema. Recover that state, delete the project and verify that another empty-directory recovery does not recreate it.
- Convert legacy durability, preserve private files and distinct draft and published sources, verify a migrated historical copy by ID and recover a confirmed configuration edit.

The earlier [recovery workflow](../../.github/workflows/recovery.yml) also exercises conditional head updates, takeover, protected reads and file cuts. The engine's WAL replay, auxiliary-store and interrupted historical-restore tests cover mechanisms below the HTTP entry points.

SQLite recovery retires queued deliveries whose outcome is unknown. The tests verify those state changes, but do not kill a process immediately after a real SMTP or HTTP provider accepts a delivery. S3 confirmation does not provide exactly-once delivery to an external service. App backups that combine an older publication with sources from another state remain explicitly rejected in S3 mode.

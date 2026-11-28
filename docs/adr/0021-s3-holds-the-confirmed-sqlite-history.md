# 0021. S3 holds the confirmed SQLite history

Status: proposed. This is an opt-in installation capability. Activation depends on the recovery and write-path checks below.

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

### Startup and snapshots

The Kernel first claims the head and starts renewing its lease. It downloads the named snapshot and follows the chain after its sequence. It checks database identity, page size, digest, sequence continuity and complete commits. It applies the pages to a temporary database, runs SQLite integrity checks and installs the database by renaming it on the same volume. It opens the app to traffic after it verifies that it still holds the same epoch. Startup with a surviving disk uses the same remote frontier as startup with an empty disk. An incompatible local file can be quarantined for diagnosis.

Start with a soft snapshot threshold of 32 MiB of confirmed WAL or five minutes of write activity. Take a consistent online snapshot at a confirmed sequence. Upload it first, then replace the head under the current lease. Keep the old chain until the new head is durable and any recovery that pinned the old head has expired. A failed snapshot leaves the previous recovery path available. Record snapshot age, bytes since the snapshot and replay time, then tune the threshold from those measurements. The first implementation downloads the full snapshot in encrypted blocks, with up to four downloads in flight. Page fetch on demand can be designed separately once restore measurements justify it.

An automatically disposable node also needs the matching app revision, account and secret metadata, and the durable objects referenced by its rows. The first protected dataset is the app's business SQLite database. Activation for a whole app requires a compatible bootstrap package in remote storage and durable attachments for that app. Installing a business database never replaces its identity or policy with an older local copy. Existing periodic copies still provide historical recovery points for operator mistakes.

### Build and verification

1. Implement versioned WAL capture and replay, the conditional S3 repository and a standalone process that holds the writer lease. Exercise the process against a real S3-compatible endpoint in CI.
2. Route protected database operations through a single Kernel-owned coordinator. Cover Actions, Functions transactions, cron, owner SQL, migrations, and replacements. Hold protected read and effect paths at the durable frontier. Integrate the coordinator and bootstrap with both Kernel binaries before offering a configuration to an operator.
3. In CI, run a stream of writes with unique IDs and record successes outside the writer. Kill it after some successful responses after S3 has stored another segment and before the writer publishes its head. Start a replacement on an empty volume with the same S3 repository. Compare every acknowledged ID, and the complete set of rows, with the published sequence. Assert separately that an uploaded segment whose head replacement failed stays out of recovery.
4. Exercise a paused writer after takeover, head replacement with a lost response, bucket unavailability, a corrupt or missing segment, WAL reset and snapshot rotation. Refuse traffic while the receiver cannot prove its recovery point.

Kernel deployment, health and operator tooling can treat this as active only after the Kernel integration passes the same crash drill through its real HTTP entry points.

## Implementation state

Both Kernel binaries can enroll one published app. On first enrollment they upload an encrypted SQLite seed and app cut. The cut carries the published code, applied permissions, app accounts, secrets, and indexed file bytes. On restart the Kernel claims the S3 head, replays SQLite, verifies the cut, and opens the app under that same lease. The next start on an enrolled volume requires its durability configuration.

Set `KONAE_DURABILITY_APP_ID`, `KONAE_DURABILITY_SECRET` and the `KONAE_DURABILITY_S3_*` connection settings. Set `KONAE_DURABILITY_BOOTSTRAP=1` for the first start from the existing published app. Remove the bootstrap setting once the seed is confirmed. A replacement Kernel uses the same app ID, repository and encryption secret on an empty volume.

Actions and Functions confirm WAL before replying. Ordinary Files writes put their bytes in the app cut before replying, and Files reads wait behind publication. Existing accounts can sign in with a password. Sessions expire when the app moves to a new Kernel. The engine bounds an encoded WAL segment at 64 MiB and closes the writer if the commit cannot be confirmed.

The protected app pauses scheduled work, notices, Calls, document rendering and File Intake consumers. The installation mail worker leaves queued links and notices pending and defers receipt writes into the app. The Kernel rejects permanent account changes, OAuth grants, signed HTTP deliveries, release apply, replacement, Owner SQL writes and changes to published settings before they touch app state. Those paths need their own publication or delivery contract.

The [installation recovery workflow](../../.github/workflows/recovery.yml) exercises both sides of the head update. It restores a published app into an empty volume, checks private file bytes and permissions, retries a commit whose response was lost, and checks that a resumed writer refuses reads and writes after takeover.

**Keep scheduled installation copies.** The S3 head supports restart at the app's latest confirmed state. Copies provide earlier recovery points and include installation state such as owner accounts and addresses. App recovery does not recreate the installation catalog.

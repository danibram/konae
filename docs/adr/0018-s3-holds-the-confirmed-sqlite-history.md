# S3 holds the confirmed SQLite history

Status: accepted. Updated 2026-12-12 for on-demand ownership and verified local recovery.

SQLite runs on the Kernel's local disk, while scheduled copies only capture periodic points in time. Installations that need acknowledged writes to survive local disk loss opt into S3-backed storage (`KONAE_STORAGE_*`) using one private bucket and one encryption secret.

## Decision

### Authoritative WAL history and conditional head

- Each protected SQLite database has one local writer and one versioned head object in S3 containing owner ID, monotonically increasing fencing epoch, lease deadline, latest snapshot, latest WAL segment, and last committed sequence.
- Writes run locally in SQLite WAL mode. The writer captures complete commits, validates WAL framing/checksums, uploads an encrypted immutable segment (page bytes independent of WAL salts), and replaces the head object with `If-Match` on its last observed ETag (`If-None-Match: *` on initial creation). A mutation is acknowledged only after S3 confirms the head update.
- Eligible queued SQL Server Actions for the same protected app can group up to 8 mutations into one WAL publication (excluding Actions with Signal, notify, document issue, or subscribe), splitting segments at 64 MiB on commit boundaries.

### Readers, lease renewal, and startup takeover

- **Installation and legacy storage.** The installation writer and legacy `KONAE_DURABILITY_*` writers renew at half-life. Readers use the local lease until the last two seconds. Startup takes over with a conditional write. Offline claims wait for the lease to expire.
- **App storage.** Under `KONAE_STORAGE_*`, a live app head can be reclaimed on startup only by the same locked volume. A fresh volume waits for an existing lease to expire. App heads have no periodic renewal. The next write claims an expired head if its confirmed state is unchanged. A protected read checks the confirmed image, including its app cut, once the verification window expires (`KONAE_STORAGE_REVALIDATE_SECONDS`, default 5 s). A changed image fences the cached writer and a failed check refuses the read.
- **Publication confirmation.** A conditional head update includes a unique revision and the renewed deadline. After an ambiguous response, read back the exact proposed head before acknowledging the write. A result that stays unconfirmed fences the local writer.
- **Snapshots and file blocks:** online snapshots rotate on a soft threshold (32 MiB WAL or 5 minutes of writes) and download in up to 4 concurrent encrypted blocks during recovery. App cuts reuse immutable S3 block references for unchanged files (matching ID, size, and SHA-256).

### What a closed SQLite image proves

A clean close can produce a receipt binding the local image's size and SHA-256 to a bucket, database and confirmed history. Checkpointing on close only consolidates transactions already confirmed in S3. An unresolved commit or failed lease release cannot authorize a reusable image. The receipt grants no ownership and does not extend the read window.

On every wake, read the current authenticated head. A receipt can replace the download of a snapshot and a verified prefix of its WAL. The remote chain must reach the same snapshot and exact tail object at the recorded sequence. Apply any suffix in order on a private staging file. A missing or invalid receipt, divergent chain or changed snapshot requires full reconstruction. Check SQLite integrity and revalidate the head before serving. A missing or unreadable head prevents opening even when the local image looks valid. [ADR-0020](0020-apps-open-on-demand-with-per-database-heads.md) covers idle cleanup and the cache budget.

### Installation storage (`KONAE_STORAGE_*`)

- One consolidated internal database (`konae.sqlite`) holds owners, projects, conversations, credentials, transfers, mail queue, and App MCP grants; each app keeps its own folder and independent protected business, identity, usage, and secrets databases (no cross-app global transaction).
- Draft sources and published sources are stored as separate immutable S3 objects. Generated `dist/` and `server/` artifacts are omitted from recovery packages; `rebuild --sources-out` / `rebuild --folder` reconstructs and verifies artifacts from published sources without touching rows or drafts.
- Scheduled historical copies share the bucket under separate prefixes. Offline historical restore writes a durable operation record in `konae.sqlite` so recovery can resume across interruptions; apps created after the copy are excluded.
- Enrollment records a pending marker before creating the first S3 head; an enrolled directory refuses silent local fallback when `KONAE_STORAGE_*` is unset. `storage-convert` migrates legacy `KONAE_DURABILITY_*` installations explicitly. Confirmed installation config (`ftp.json`, `mcp-app-clients.json`, `mail-key`) is materialized and verified at startup (`storage-config-save` for offline edits).

## Rejected options

- **Uploading the full SQLite file per commit.** Scales write latency and bandwidth with total database size.
- **Checking the S3 head on every read.** Added 10–15 S3 round trips per request (200–500 ms) to guard against an automatic failover mode Konae does not have.
- **Combining all apps into one SQLite file.** Breaks per-app SQL isolation and single-folder export.

## Consequences

- After local volume loss, recovery reconstructs acknowledged writes from the confirmed snapshot and segment chain, checks the temporary image and replaces it by rename before admitting traffic.
- Recovery retires queued external deliveries (SMTP/HTTP calls) whose outcome is unknown; S3 confirmation does not provide exactly-once delivery to external providers.
- See [Installation storage in S3](../operate.md#installation-storage-in-s3) and [Legacy app recovery](../app-recovery.md) for operator commands.

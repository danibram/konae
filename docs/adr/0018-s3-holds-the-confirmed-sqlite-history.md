# S3 holds the confirmed SQLite history

Status: accepted. Updated 2026-12-10 (configurable lease duration, pooled renewal, and self-healing after S3 outages).

SQLite runs on the Kernel's local disk, while scheduled copies only capture periodic points in time. Installations that need acknowledged writes to survive local disk loss opt into S3-backed storage (`KONAE_STORAGE_*`) using one private bucket and one encryption secret.

## Decision

### Authoritative WAL history and conditional head

- Each protected SQLite database has one local writer and one versioned head object in S3 containing owner ID, monotonically increasing fencing epoch, lease deadline, latest snapshot, latest WAL segment, and last committed sequence.
- Writes run locally in SQLite WAL mode. The writer captures complete commits, validates WAL framing/checksums, uploads an encrypted immutable segment (page bytes independent of WAL salts), and replaces the head object with `If-Match` on its last observed ETag (`If-None-Match: *` on initial creation). A mutation is acknowledged only after S3 confirms the head update.
- Eligible queued SQL Server Actions for the same protected app can group up to 8 mutations into one WAL publication (excluding Actions with Signal, notify, document issue, or subscribe), splitting segments at 64 MiB on commit boundaries.

### Readers, lease renewal, and startup takeover

The operator transfers ownership by restarting or moving the Kernel. Stopping it leaves its lease in place.

| Claim | When the Kernel uses it | If the lease is active |
| --- | --- | --- |
| `HeadClaim::Startup` | Normal server startup | The new process logs the old deadline and advances the epoch immediately with `If-Match`. |
| `HeadClaim::WhenFree` | Internal transfers and offline commands | The operation refuses the claim. Retry after the deadline. |

The old Kernel cannot overwrite the new writer. If left running, it stops serving the database at the next renewal or write.

A shared read guard keeps queries, eligible GET Functions and POST idempotency checks from seeing uncommitted local writes. With more than two seconds left on a valid lease, reads skip the S3 head request. External write guards also reuse fresh leases. The mail worker checks for pending jobs and notice receipts before opening a write connection.

Four workers stagger conditional PUT requests around the midpoint of each lease. They share one S3 client per bucket configuration. The default lease lasts 15 seconds. `KONAE_STORAGE_LEASE_SECONDS` accepts 15 to 300 seconds.

The Kernel retries transient errors with bounded head checks and reconciliation. If S3 remains unavailable when the lease expires, the database enters `Suspended` and requests return HTTP 503. When S3 recovers, the Kernel uses `If-Match` to reclaim an unchanged head. If another Kernel has replaced the head, the old writer enters `Stopped` permanently. See [Writer leases in S3](../operate.md#writer-leases-in-s3).

#### Snapshots and file blocks

Online snapshots rotate at a soft threshold of 32 MiB of WAL or five minutes of writes. Recovery downloads up to four encrypted blocks at a time. The Kernel reuses immutable S3 blocks for files with the same ID, size and SHA-256.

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

- Any acknowledged write survives local volume loss; recovery replays snapshot + segment chain into a temporary file, runs integrity checks, and swaps by rename before opening traffic.
- Recovery retires queued external deliveries (SMTP/HTTP calls) whose outcome is unknown; S3 confirmation does not provide exactly-once delivery to external providers.
- See [Installation storage in S3](../operate.md#installation-storage-in-s3) and [Legacy app recovery](../app-recovery.md) for operator commands.

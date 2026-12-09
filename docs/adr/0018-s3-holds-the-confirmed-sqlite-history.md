# S3 holds the confirmed SQLite history

Status: accepted. Updated 2026-12-09 (manual startup ownership and local lease read margin).

SQLite runs on the Kernel's local disk, while scheduled copies only capture periodic points in time. Installations that need acknowledged writes to survive local disk loss opt into S3-backed storage (`KONAE_STORAGE_*`) using one private bucket and one encryption secret.

## Decision

### Authoritative WAL history and conditional head

- Each protected SQLite database has one local writer and one versioned head object in S3 containing owner ID, monotonically increasing fencing epoch, lease deadline, latest snapshot, latest WAL segment, and last committed sequence.
- Writes run locally in SQLite WAL mode. The writer captures complete commits, validates WAL framing/checksums, uploads an encrypted immutable segment (page bytes independent of WAL salts), and replaces the head object with `If-Match` on its last observed ETag (`If-None-Match: *` on initial creation). A mutation is acknowledged only after S3 confirms the head update.
- Eligible queued SQL Server Actions for the same protected app can group up to 8 mutations into one WAL publication (excluding Actions with Signal, notify, document issue, or subscribe), splitting segments at 64 MiB on commit boundaries.

### Readers, lease renewal, and startup takeover

- **Manual ownership:** ownership changes only by operator action (restarting or moving the Kernel). Process startup (`HeadClaim::Startup`) claims the head immediately by advancing the epoch with `If-Match` even when the previous lease has not expired, logging the prior deadline when active. Internal takeovers and offline commands (`HeadClaim::WhenFree`) still refuse while a lease is valid. Stopping a Kernel does not release the S3 lease.
- **Local reads:** a shared read guard keeps queries and eligible GET Functions (and POST idempotency prelookups) away from uncommitted local writes. While the local lease is valid and more than **2 seconds** remain before its deadline, reads are served locally without an S3 head GET. The writer renews the lease with a conditional PUT at half-life (~7.5 s remaining), so a mistakenly running old Kernel stops serving at its next renewal or write (~8 s) and can never overwrite the new writer. When the local lease is inside the 2 s margin, lost, or uncertain, reads verify the head in S3 first.
- **Snapshots and file blocks:** online snapshots rotate on a soft threshold (32 MiB WAL or 5 minutes of writes) and download in up to 4 concurrent encrypted blocks during recovery. App cuts reuse immutable S3 block references for unchanged files (matching ID, size, and SHA-256).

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

# Serve from disk and replicate to S3 in the background

Status: experimental. An installation must enroll in this mode.

With [installation storage](0018-s3-holds-the-confirmed-sqlite-history.md), the Kernel confirms every write in S3 before it answers. A slow or unreachable bucket delays or refuses writes for every app. Some operators have a persistent volume and would accept losing recent changes if that volume is destroyed.

## Decision

Offer a second storage mode, `disk-async`. Keep synchronous S3 storage and plain local storage as they are.

| Mode | What confirms a write | After losing the volume |
| --- | --- | --- |
| Local, without `KONAE_STORAGE_*` | The local SQLite commit | Restore the last copy |
| Synchronous S3, with `KONAE_STORAGE_*` | The new head in S3 | Recover every confirmed write from S3 |
| `disk-async` | The local SQLite commit with `synchronous=FULL`. Selected actions also wait for an S3 point. | Recover to the last completed point. The gap grows while S3 is unreachable. |

- **Points, not commits.** A background task captures a consistent set of databases and files, uploads the encrypted blocks that S3 lacks and publishes a manifest. A restore returns to a complete point.
- **One writer.** A separate authority directory records which volume may write and the ordered history of revocations. The Kernel refuses to start without it. The provider must stop the old machine before another one takes over, because a file lock cannot stop a cloned volume.
- **Access review after a restore.** A point can predate a revocation. The recovered installation stays in maintenance until the operator reviews app permissions and reconciles with the original authority.
- **Explicit migration.** Changing mode takes an offline command in either direction. An upgrade or a changed variable cannot change where confirmed data lives.

## Selected actions

An operator can [require an S3 point for selected actions](../disk-async.md#require-s3-for-selected-actions) with full replication. The local commit remains authoritative. The runtime and HTTP Functions mark the response using the action or allowlist of the release that ran. The outer request handler waits after releasing the locks that the copy must acquire.

The worker takes the current group of waiting requests before it starts a cut. Only a verified publication can confirm that group. A request that arrives during the attempt waits for another cut. This ordering works without comparing timestamps. A timeout ends the wait and leaves the worker running. Retrying replication never repeats a mutation.

## Trade-offs

Resident apps keep reading and writing during an S3 outage. In exchange, the disk becomes the only place that holds the newest changes. Use synchronous S3 storage when losing a confirmed write is unacceptable.

All apps stay on disk in this mode. Opening apps on demand from S3 still needs synchronous storage.

## Before production

[Run Konae on persistent disk](../disk-async.md) lists the commands, limits and drills. Writer handoff at a real provider and physical power loss are still untested. Eviction of idle apps is not implemented. The [plan in Spanish](../plans/disco-primario-s3-asincrono.md) sets the conditions for a pilot.

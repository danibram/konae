# Historical copies preserve installation and app recovery points

Status: superseded by [ADR-0028](0028-a-restore-point-names-what-the-bucket-already-holds.md) for the copies that an installation keeps in its own bucket. The contract below still applies to directory copies, to separate copy buckets and to the bucket layout of 0.29.

The [live S3 history](0018-s3-holds-the-confirmed-sqlite-history.md) compacts old segments. An operator who needs to undo a deletion must be able to recover an earlier point after compaction. A historical copy preserves the installation's authority. [Export and import](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md#export-and-import) transfer an app to a new owner or installation.

## Current recovery contract

### Capture a complete point

On local disk, the Kernel captures the installation stores and app folders under a common cut. A directory or bucket can hold the copy. A bucket that holds only uploaded files still requires local SQLite snapshots. Copies retain their own file bytes so deleting a live upload cannot break a restore.

With installation storage, the Kernel enumerates enrolled apps from the catalog. It captures each app's four authenticated heads under that app's barrier, then verifies their objects outside the barrier. The point includes the app cut, files and published and draft sources. A dormant app needs neither a writer nor a local image. The private SQLite cache stays out.

After releasing the capture barrier, the Kernel saves the [captured WAL tail](0018-s3-holds-the-confirmed-sqlite-history.md#keep-the-active-wal-tail-in-the-head) as one complete segment under its reserved key. A repeated copy can reuse the authenticated segment in its local cache. If a conditional upload fails, the Kernel reads the object from S3 and checks its digest. Only the captured head changes. Classic and v3 copies include the exact history at that sequence and restore without access to the live bucket.

History objects are immutable, so a copy keeps the encrypted objects it read and the next copy downloads only new ones. Each object has a stable path in the copy, `.konae/durable/{identity}/{key}.envelope`, so a write does not rename the rest of its database's history. A new snapshot can reuse blocks from its predecessor. The copy downloads the blocks it lacks. Live recovery never reads the kept objects. An S3 copy compares the ETag of each object it checked before. An ETag shows a replaced or missing object. It cannot show bytes that the provider damaged, so once a week a copy downloads the live history and the stored objects again.

A configured v3 target writes a combined point and separate installation and app streams. The publisher reserves child points until the signed installation manifest records their exact IDs in `.konae/copy-v3-app-points.json`. A failed child blocks the split parent. Successful siblings remain usable. Retention protects every child that a retained parent names.

### Choose the restore scope

| Operation | Required checks and effect |
| --- | --- |
| [Full restore](../operate.md#restore) | Install into an empty directory. Verify the combined point if present. Corruption fails verification. Only an absent combined point allows split recovery, which requires every named child. Only older manifests without the mapping may select the latest eligible child at or before the cut. |
| [Historical S3 restore](../operate.md#restore-an-earlier-s3-copy) | Rewind the confirmed state through new head versions. The installation records progress in `konae.sqlite` so an interrupted operation can resume. Apps created after the cut fall outside the selected point. |
| [Verify one app](../operate.md#verify-one-app-while-other-apps-run) | Replay a signed split v3 point in isolated storage. Check sources, files and revocations. Discard the result. The live volume stays untouched. |
| [Restore one running app](../operate.md#restore-one-running-app) | On Unix with installation storage, require matching project and app IDs, the same hostname and publication, and a usable build. Pause the selected app for the swap. Other apps can continue serving. |
| [Restore one app offline](../operate.md#restore-one-app-from-a-split-v3-copy) | Stop the Kernel for a different publication, a required rebuild or an installation without live restore. Select the signed installation point and verify its named child and a safety copy. |

Both single-app paths apply revocations, invalidate the selected app's sessions and journal the swap of its folder and four stores. Other apps keep their data. An interrupted swap can require a restart.

Live restore takes a safety copy before draining the app. It cancels the swap if the app's four histories or source versions changed during the copy. This preserves writes made while the copy ran.

### Preserve revocations

The Kernel writes account suspensions and API key revocations to every copy target before reporting success. An unavailable target can therefore make the operation report an error. Restore applies suspensions and revocations only. Replaying a resumption from an incomplete record could reopen access.

`KONAE_COPY_SECRET` encrypts S3 copies and signs manifests and revocation entries. Signatures detect changes to an entry. They cannot detect deletion or rollback of the whole record. If a full restore cannot read the record, the installation stays in maintenance until reconciliation or an explicit operator decision. A single-app rewind requires the signed record.

## Consequences

Full restore clears sessions, credentials for agents, open challenges and unfinished transfers. Existing API keys stay usable unless revoked, because external programs still address the same app. Restore retires pending mail and calls whose outcomes may have changed since the cut. It keeps run history and resets schedule cursors. See [What restore clears](../operate.md#what-restore-clears).

## Proposed scaling work

The current publisher still stages data and writes a combined point. A v3 S3 target downloads the previous app point before it reuses it. Raising reader, timeout and manifest limits would leave the cost of a global cut proportional to the installation. Independent scheduling would need bounded concurrency, retention and retries. Server-side copies would need verified source, destination and encryption context. Measure bytes through the Kernel and writer wait time, and test both restore formats before changing the publisher. See the [scaling plan](../plans/escalar-apps-durables.md) and [evidence](../plans/evidencia-apps-durables.md).

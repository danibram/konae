# The app's file index controls access across stores

Status: accepted.

Uploads can outgrow the Kernel's disk. Moving bytes to a bucket must preserve file IDs, access checks and the ability to export the app.

## Decision

### Access follows the index

`data/files/index.json` records existing IDs, uploaders, visibility and sizes. The Kernel uses it to list files, check access and enforce quota. Fetching the index from the bucket on every request would make those checks depend on a remote listing.

- `miniapp.files.upload` requires a signed-in app user. Ordinary uploads default to private. Only the uploader may change visibility or delete the file. Visitors on public apps can list and read public files.
- `files.fileAccess: "app-users"` shares ordinary uploads with signed-in users, including existing files. A legacy manifest that repeats this grant agrees with the current policy only when Files is enabled with the same grant. A destination read query and uploader-only access for [FTPS member uploads](../ftps.md) take precedence. An API key cannot substitute for a required app session.
- `miniapp.files.url` returns a same-origin path. The Kernel checks access before returning bytes or a 304. Missing and inaccessible files return 404. A private app requires authentication before lookup. See [The file read path](../reference/routes-and-calls.md#the-file-read-path).

Bytes never change under an ID. An ETag based on ID and size allows revalidation without reading the store. `private, no-cache` permits storage but requires a fresh check. A positive cache lifetime could expose a file after revocation. Signing out cannot erase bytes a device already cached. The Kernel sends active content such as HTML and SVG as `application/octet-stream`.

### Retained Files and Intake

When a signed-in Function saves to a retained destination with an Intake consumer, the file index records the consumer digest. The dispatcher registers the version and its jobs together in SQLite. Intake reuses the Files ID and bytes. A restart can finish registration from the index. A direct upload or a later change to the declaration does not enqueue old files.

A [Markdown computation](../file-intake.md#publish-markdown-without-a-session) has no user actor or Action grant. The Kernel checks the original and the release again before publishing the result. It can retry the computation because the job's save key identifies the derivative and the publication mutations commit with the effect record and job completion. The file write is separate. A read rule that requires a committed revision keeps an unfinished derivative out of other users' results.

[Transfer and restore](../file-intake.md#move-and-recover) must pair every indexed delivery with its Intake version. Replacing only the database requires checking the index that will stay in place. Otherwise the dispatcher could treat a completed delivery as new.

### Storage and failure order

`FileStore` handles writes, ranged reads, deletion and listing per Deployment. Bytes live in `data/files/` or a private bucket. With [one folder per app](0027-each-app-has-one-folder-in-the-bucket.md), the key is `apps/<app>/files/<file id>`. Only the earlier layout supports [named S3 keys](../operate.md#put-existing-files-under-named-s3-keys). Public or presigned object URLs would bypass the Kernel's access, integrity, quota and audit checks.

An upload goes through the Kernel, which verifies size and SHA-256 and writes the object before adding its index entry. A delete removes the entry first. Either interruption can leave an orphan. On disk and in the earlier bucket layout, offline `files-reconcile` removes unreferenced objects it owns after an hour. On layout 2 it leaves them to the [sweep](0028-a-restore-point-names-what-the-bucket-already-holds.md#the-sweep), since a point may still need them. [S3 recovery](0018-s3-holds-the-confirmed-sqlite-history.md#authoritative-wal-history-and-conditional-head) confirms the index and referenced blocks in the app cut. When an old index lacks a SHA-256, the Kernel can reuse the digest and store version from the previous cut if the ID, size and storage method still match. This avoids downloading old uploads when a user adds a file.

With [installation storage](0018-s3-holds-the-confirmed-sqlite-history.md#idle-close-and-verified-reuse), the Kernel can verify or recover the index without downloading uploads. It checks the requested object's digest on download.

For a full download over 64 KiB, the HTTP response reads from S3 as it needs more bytes. Every read through `FileStore` has its own HTTP/1.1 connection to S3 while it lasts, and a slow client keeps it open longer. All other S3 requests use another client. Over HTTP/2 they would all share one connection and its limit on unread bytes, so a few paused downloads would hold back the reads and writes of every app. Through a proxy, the SDK already gives each request its own connection. The Kernel holds no app lock during the transfer and keeps no separate queue of unread bytes. Dropping the response releases the reader. S3 can close the connection while a client is paused. In a local test, MinIO kept downloads that paused for 25 seconds and closed those that paused for 35. The Kernel then requests the remaining bytes with `Range` and `If-Match`, and the same SHA-256 covers both responses. If the object changed or S3 sends no more bytes, the download ends as incomplete. The Kernel withholds the last byte until the size and SHA-256 match. On a mismatch it closes the connection, so the browser reports an incomplete download.

For range requests and files up to 64 KiB, the Kernel checks the whole file before sending any bytes. It returns HTTP 503 on a mismatch.

A store that can replace a file under the same ID keeps the app's lock until it has opened the file. With one folder per app, `If-None-Match` makes S3 refuse a replacement, so the download needs no lock. The Kernel reads the index again after it opens the file. If the entry changed, it waits until S3 confirms or refuses that change, and answers 404 if the file is gone. When a retry finds its bytes already stored, the store tells the [sweep](0028-a-restore-point-names-what-the-bucket-already-holds.md#the-sweep) to keep them.

`files-store.json` prevents opening the wrong store. Offline `files-migrate` copies and verifies each file before switching stores and deleting old bytes.

## Consequences

Export reads the indexed bytes and import writes through the destination's store. The destination's [file limits](../limits.md#files) apply. Refusals name the configured limit. The editor preview always caps a file at 2 MiB. A bucket used for uploads alone leaves SQLite on local disk.

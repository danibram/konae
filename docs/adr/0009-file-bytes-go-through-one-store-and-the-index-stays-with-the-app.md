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

### Storage and failure order

`FileStore` handles writes, ranged reads, deletion and listing per Deployment. Bytes live in `data/files/` or a private bucket. [Named S3 keys](../operate.md#put-existing-files-under-named-s3-keys) can change placement without changing logical folders or IDs. Public or presigned object URLs would bypass the Kernel's access, integrity, quota and audit checks.

An upload goes through the Kernel, which verifies size and SHA-256 and writes the object before adding its index entry. A delete removes the entry first. Either interruption can leave an orphan. Offline `files-reconcile` removes unreferenced objects older than one hour. [S3 recovery](0018-s3-holds-the-confirmed-sqlite-history.md#authoritative-wal-history-and-conditional-head) confirms the index and referenced blocks in the app cut. Unchanged IDs with matching size and SHA-256 can reuse blocks.

With [installation storage](0018-s3-holds-the-confirmed-sqlite-history.md#idle-close-and-verified-reuse), the Kernel can verify or recover the index without downloading uploads. It checks the requested object's digest on download. A mismatch fails that download with HTTP 503 while unrelated queries can continue.

`files-store.json` prevents opening the wrong store. Offline `files-migrate` copies and verifies each file before switching stores and deleting old bytes.

## Consequences

Export reads the indexed bytes and import writes through the destination's store. The destination's [file limits](../limits.md#files) apply. Refusals name the configured limit. The editor preview always caps a file at 2 MiB. A bucket used for uploads alone leaves SQLite on local disk.

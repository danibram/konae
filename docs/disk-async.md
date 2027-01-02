# Run Konae on persistent disk with an asynchronous S3 replica

This mode is experimental. Use a disposable installation for the drill. Keep one Kernel on an exclusively attached persistent volume. By default the Kernel answers writes after the local commit. You can [require S3 for selected actions](#require-s3-for-selected-actions). A background task captures a consistent set of databases and files on startup and after each interval. It releases the write barrier before uploading encrypted blocks and publishing the manifest. A failed transfer leaves the last confirmed point in place. The next attempt captures the current state without replaying requests.

A process restart can use the same disk during an S3 outage. If the disk is destroyed too, recovery stops at the last usable remote cut. That gap can grow throughout an outage. The Kernel locks both the data directory and an independent writer authority. Before moving a volume, fence the previous machine at the provider and confirm it has lost write access. Directory locks alone cannot fence another machine with its own clone of both volumes.

## Create an installation

Mount the primary at `/data` and a private persistent directory at `/authority`. Give each installation its own authority. Use a separate failure domain and storage that supports Unix locks, SQLite transactions and durable flushes. The authority must survive loss of the data disk. It stores the current writer and an encrypted, ordered history of revocations. Protect it against deletion and rollback. A rollback of the entire authority can erase evidence of newer revocations. An unavailable authority prevents startup and new revocations. Supply the existing `KONAE_STORAGE_S3_ENDPOINT`, region, bucket, access key, secret key and path style settings as appropriate. Supply `KONAE_STORAGE_SECRET` from outside the volume. Keep a second copy of this secret outside the machine and the bucket. A lost secret makes the points unreadable.

```sh
export KONAE_DATA_DIR=/data
export KONAE_STORAGE_AUTHORITY_DIR=/authority
export KONAE_STORAGE_MODE=disk-async
export KONAE_STORAGE_S3_SCOPE=all
export KONAE_STORAGE_SYNC_SECONDS=60
konae storage-migrate init
konae
```

If the provider supplies a volume ID, set `KONAE_STORAGE_VOLUME_ID` from trusted machine configuration before enrollment. Konae checks it along with the local device and inode of each directory. A changed device number after a move can also block startup. Do not edit the marker to bypass a mismatch. This experimental format requires a fresh enrollment. For a previous disk prototype, use its matching binary to migrate back to synchronous S3 before following the migration below.

Run `init` once on an empty volume. Save the repository ID with the installation's recovery instructions. Never run `init` automatically on start. Missing mounts must fail startup. Without any storage variables Konae keeps its local behavior. Existing `KONAE_STORAGE_*` installations continue to use synchronous S3 until explicitly migrated.

| Scope | Encrypted content | Recovery |
| --- | --- | --- |
| `all` by default | Installation and app databases, configuration, drafts, published code, file indexes, private files and revocations | Full restore with an access review |
| `databases` | Installation SQLite stores and each app's database, identity, usage and secrets stores, plus revocations | Offline extraction. Supply matching code and attachments separately. |
| `assets` | Published static and server artifacts, file indexes and blobs. Indexes can include filenames and owner IDs. | Offline extraction. Authorization still needs the app databases. |

Keep all apps resident. Provision free space for staging, database snapshots and a second copy during verification. The worker checks S3 before staging each cut. Normal runs retain one staging cut and reuse remote blocks. The interval starts after the previous run. Set it between 1 and 86400 seconds. The worker retries failures with jitter and a delay capped at 60 seconds. After verifying publication it retains the latest 24 points and the newest point per UTC day within 30 days. Monitor `retentionPending` and bucket growth. Never delete shared blocks by age.

Suspensions and revocations of app invitations, API keys and passkeys use the authority without waiting for S3. A separate worker sends the encrypted entries in order and reads them back. It retries failures after five seconds, independently of the snapshot interval. The assets scope keeps this history off S3. The authority remains necessary for recovery under every scope. An interruption between recording intent and committing a change may require an operator to review a denial after recovery.

Do not set `KONAE_STORAGE_BOOTSTRAP`, legacy durability, a direct S3 file store or remote `KONAE_COPY_*` targets in this mode. Keep the scope, endpoint, bucket, volume identity and secret stable. Independent directory copies follow their own policy.

## Require S3 for selected actions

On an enrolled `disk-async` installation with scope `all`, set this variable on the serving Kernel and restart it.

```sh
export KONAE_STORAGE_DURABLE_ACTIONS=app_knowledge_base_example/notes.save
```

Use the deployment ID and the exact Server Action name. Separate pairs with commas. The Kernel refuses spaces, wildcards, duplicates, empty entries, invalid names, other modes and partial scopes. Unset the variable to clear the list. Apps can be published after startup, so the Kernel checks syntax at startup and matches names at request time. Check the IDs and action names again after a rename.

| Request | When the Kernel waits for S3 |
| --- | --- |
| Direct runtime SDK action or a published App MCP action tool | The action succeeds and its pair is listed. |
| HTTP Function POST | The published Function allows at least one listed action. This covers successful responses and matching receipt replays, even when the handler skips that action. |
| Function GET, an action's own HTTP route, scheduled work, intake, owner tools or standalone file operations | The selector does not cover these paths. |

In the knowledge-base example, both `POST /api/notes` and `POST /api/scan-document` allow `notes.save`. The selector above covers both. Their `files.save` operation writes files that the full copy includes. Only Server Actions belong in the selector.

For a listed `kind: signal` action, the Kernel waits for Usage to commit the Signal before requesting a copy. If the queue drops the event or Usage cannot confirm the write, the SDK receives an action error. The usual exclusion for owners who enter as an app user still applies.

SQLite uses `synchronous=FULL` for local writes. The Kernel flushes local file contents before renaming them and syncs their directory. Use storage that honors these flushes. A critical request releases its locks after the local commit and wakes the same worker that takes periodic copies. Requests already waiting can share the next cut. An upload already in progress cannot confirm them. The worker publishes the full point and reads its authenticated manifest back. Later writes can change the same rows before the cut.

Allow up to 30 seconds for confirmation after the handler finishes. A failed attempt or an expired wait returns HTTP 503. **The local commit stands.** The wait includes retention cleanup and the status update, so a timeout can occur after S3 has the point. The worker continues copying the current state without executing the action again. Other requests can still write locally while S3 is down.

- For a Function, retry with the same actor, request and `Idempotency-Key`. The Kernel checks the currently published Function's action list on every retry. If it still includes a listed action, a matching receipt waits for a new point before returning `409 idempotency_replay`. Otherwise the replay can return 409 without waiting for S3. Read current state through an authorized query.
- For a direct action, check the result before resubmitting. A second call can execute the mutation again.

## Observe and restore

Run `konae storage-migrate status` on the volume. The public health response includes `diskReplica`. Alert on repeated failures, low free space and `lastCutAgeSeconds` beyond your loss budget. A missing age means there is no recorded success. The Kernel can keep serving during a replication failure. A confirmed manifest is evidence of publication. A separate restore checks every downloaded block.

With the Kernel stopped, `konae storage-migrate sync` creates a point immediately. For recovery set the same destination, scope and secret on an empty, isolated volume. Use `points REPOSITORY` to list candidates and `inspect REPOSITORY POINT` to authenticate a manifest. Treat the inventory as private. `extract REPOSITORY POINT NEW_DIRECTORY` reconstructs files for inspection and blocks that directory from serving.

```sh
konae storage-migrate points "$repository"
konae storage-migrate inspect "$repository" "$point"
konae storage-migrate restore "$repository" "$point"
```

Full restore checks databases, file references and published artifacts, invalidates sessions and enters maintenance. It checks the snapshot against the enrolled authority and reapplies later revocations. Keep the new repository ID. The S3 copy alone permits offline extraction. Reopening requires the original authority.

Keep the Kernel stopped. Check app-defined roles, memberships and other app permissions against an independent current record. Konae cannot infer them from arbitrary SQL. Resolve discrepancies before acknowledging that review. Fence the old writer and run the following command on the recovered volume.

```sh
konae reconcile --from "$KONAE_STORAGE_AUTHORITY_DIR" --reviewed-access
```

Reconciliation checks the chain again, applies any newer revocations and transfers the writer grant before clearing maintenance. A missing, foreign, truncated or damaged record blocks promotion. Disk mode refuses `--without-record`. A previously active volume and competing restores become stale after promotion.

## Migrate in both directions

1. Stop traffic, workers, timers, external writers and every Kernel using the installation. Keep an independent verified backup. Record the original volume, binary, bucket, settings and credential references. Run the new binary with the original synchronous storage settings, bootstrap unset. Use a separate empty volume outside the source tree. The command performs normal recovery on the source, which can renew leases and reconcile pending work. Treat it as an offline operation.
2. Export `KONAE_STORAGE_AUTHORITY_DIR` with the path of a fresh mounted authority. Set the optional provider ID for the destination. Run `konae storage-migrate to-disk /new-volume all`. This opens dormant apps and materializes their databases, stored builds, files and drafts. It checks the source heads again after staging. An unavailable source or missing artifact blocks the migration. Keep the original stopped. A pending destination cannot serve.
3. Switch `KONAE_DATA_DIR` to the new volume, set mode and scope as above and keep the original S3 settings. Run `konae storage-migrate activate`. It publishes the first point in a new prefix, restores it independently and checks the files before removing the pending marker. Retry an interrupted activation against the same staged bytes. If staging itself failed, start again in another empty directory. Keep both volumes until acceptance.
4. Start only the new Kernel. Test owner and app sign-in, permissions, a write and a private download. Record any new writes. From this point the original bucket is stale.
5. To return, stop the disk Kernel and all writers. Keep disk mode active for `konae storage-migrate stage-s3 /return-volume`. This copies the current disk state. Switch the data directory to that staging volume. Unset the mode, scope, sync interval, authority path, provider ID and `KONAE_STORAGE_DURABLE_ACTIONS`. Configure a **new empty bucket** for synchronous storage and set `KONAE_STORAGE_BOOTSTRAP=1`. Run `konae storage-migrate to-s3`. It uploads and checks files and enrolls all databases and builds without serving traffic. If interrupted, run it again on the same directory. If it says that the directory changed, repeat staging from the stopped source into another empty volume and use the same bucket.
6. Unset bootstrap. Keep the disk Kernel stopped. Start Konae on a clean volume with the new bucket. If `to-s3` was interrupted, first wait for `KONAE_STORAGE_LEASE_SECONDS` to pass. `to-s3` writes [one folder per app](adr/0027-each-app-has-one-folder-in-the-bucket.md), which versions before 0.30 cannot read. Check the same accounts, rows, drafts, published pages, permissions and files. Only then change traffic. The operator must prevent an independent restart of the stale installation.

## Exercise it locally

Put [RustFS and `mc`](../README.md#tests) on PATH. The harness strips storage credentials and uses disposable loopback endpoints. Use `--previous` to supply a compatible older binary. The optional clinic test reads local declarations, compiled artifacts and function sources. It uses synthetic accounts and rows.

```sh
python3 tests/smoke/with-rustfs.py python3 tests/smoke/disk-scopes.py "$binary"
python3 tests/smoke/with-rustfs.py python3 tests/smoke/disk-async.py "$binary" --previous "$old_binary" --outage 120 --clinic-source "$clinic/app"
python3 tests/smoke/with-rustfs.py python3 tests/smoke/disk-clinic.py "$binary" "$clinic" "$runner" "$preparer"
```

The last test needs Playwright, Chromium, and a runner and preparer from the same build. These drills cover process death. Test physical power loss, exclusive volume attachment and loss of the machine with the selected provider before any live rollout.

## Check the failure boundary

Run the [volume loss, power and handoff drills](../tests/smoke/power/README.md) before a pilot. Keep the approved storage identity outside the volume. A clone of both volumes on another machine may reproduce local device and inode values. If the original writer is unreachable, keep the replacement offline until the provider confirms the old machine cannot write. Only then attach the approved volume and verify recent writes before admitting traffic.

To survive loss of a primary disk while S3 is down, require an independent synchronous copy at the storage layer and verify what happens when redundancy degrades. If a single remaining copy is unacceptable, stop acknowledging writes until redundancy returns. An asynchronous point alone cannot recover unsent changes.

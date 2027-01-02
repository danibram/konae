# Operate an installation

To keep serving from persistent disk during an S3 outage, see [asynchronous replication and migration](disk-async.md). This experimental mode requires explicit enrollment.

An installation is one running Kernel and its data directory. This page lists what an operator sets up, in order, and every setting the Kernel reads.

An installation runs as one of two binaries, both built from `kernel-rs`:

- `konae` is Konae. It is the Kernel with owner accounts, the owner's MCP on `/mcp`, OAuth and the project list. When `KONAE_EDITOR_DIR` names a folder, it also serves the built editor. `bun run dev:local`, `bun run kernel` and `Dockerfile.konae` run it. It prints `Konae listening on <port>`, and `Serving the editor at <origin>` when it serves the editor.
- `kernel` is the Kernel alone. It serves the app folders under `apps/` of its data directory and reads no owner, credential or project list. `konae dev`, `Dockerfile.kernel` and an exported folder's `compose.yaml` run it. It prints `Kernel listening on <port>`.

```mermaid
flowchart TB
  C["Browser or service"] -->|HTTPS| P["TLS proxy"]
  P -->|Keep the Host header| K["konae or kernel"]
  K --> L[("Local data")]
  K -.-> S[("S3 bucket")]
  K -.-> M["Mail service"]
```

The proxy terminates TLS for the domain, subdomains and custom domains. It forwards the original host to one server process. The solid line leads to `KONAE_DATA_DIR`. The dotted lines show optional S3 storage and mail delivery.

In local mode the data directory holds the authoritative state. With [installation storage in S3](#installation-storage-in-s3), SQLite runs locally and the bucket holds the confirmed history. [Choose a recovery path](./reference/store-inventory.md#which-operation-to-run) based on what you lost and which state you need.

## Set up an installation

1. **Pick the binary.** Run `konae` when owners make and manage apps on this installation. Run `kernel` to serve exported app folders with no owners. Each release publishes both as images. See [Use a published image](./releasing.md#use-a-published-image).
2. **Set the data directory.** Set `KONAE_DATA_DIR`. A sleeping S3-backed app may have only part of its folder there. Choose local storage or review the verified scope of [installation storage in S3](#installation-storage-in-s3). See [Data directory and copies](#data-directory-and-copies).
3. **Make it reachable.** Set the setup key, the domain, the proxy and the trusted proxies. See [Before a Kernel is reachable](#before-a-kernel-is-reachable).
4. **Set up email.** Pick a mail transport and require verified accounts. [The first email](#the-first-email) gives the order.
5. **Plan recovery.** Synchronous S3 storage schedules [restore points](#restore-points-in-the-bucket) on layout 2 and bucket copies on layout 1. Keep an independent copy on another disk. In local mode, set `KONAE_COPY_DIR`, `KONAE_COPY_S3=1` or both. See [Data directory and copies](#data-directory-and-copies).
6. **Choose where file bytes live.** Installation storage uses its bucket. In local mode, leave bytes in each app folder or set `KONAE_S3_BUCKET`. See [File bytes in a bucket](#file-bytes-in-a-bucket).
7. **Admit owners.** On `konae`, the setup key creates the first owner. Every later owner needs an invitation code you issue. See [Owner admission](#owner-admission).
8. **Add what the apps need.** Documents, FTP / FTPS, App MCP and Functions each need operator setup. See [Configure Documents, OCR, FTPS and App MCP](#configure-documents-ocr-ftps-and-app-mcp), [Function workers](#function-workers) and [Owner sign-in with Clerk](./clerk-owner-access.md).

## Check it worked

- The server prints `Konae listening on <port>` or `Kernel listening on <port>`.
- `/_konae/health` reports the mail transport, whether it is sending, the queue depth, and the result of each copy target under `copies.targets`.
- On `konae`, the owner tool `mail_status` with `refresh: true` answers `sending: true` once the sender preflight passes.
- On `konae`, the first owner signs in at `/_konae/owner/login`.

## Verify an upgrade

When moving to 0.30.3, [prepare published Functions](#prepare-functions-before-an-upgrade) with the new image before switching servers. Upgrade the Kernel before the editor. A binary upgrade leaves the S3 layout in place. Schedule a separate stop for [conversion](#move-an-installation-to-one-folder-per-app).

Keep an operator-owned list of critical routes outside the served tree. Include a stable page for each critical hostname. Use the SHA-256 of the expected HTTP response body with identity encoding. Promotion requires a health check, a published page and an authenticated query. Use a separate synthetic account for the query. Only configure a named read action that you have checked. The verifier sends the configured action to the app. It cannot infer whether an action mutates rows.

```json
[
  {"kind":"health","name":"process","url":"https://editor.example.org/_konae/health"},
  {"kind":"page","name":"calendar","url":"https://calendar.example.org/","sha256":"REPLACE_WITH_PAGE_SHA256"},
  {"kind":"query","name":"private rows","url":"https://probe.example.org/_konae/mcp","cookieEnv":"PROBE_COOKIE","action":"entries.mine","expected":[]}
]
```

Run `python3 ops/verify-deployment.py /etc/konae/probes.json` through the public proxy before stopping and after starting. Supply the entire app cookie in the named environment variable. The command exits nonzero for missing probes, redirects, failures or changed results. It prints names, durations and outcomes. Keep probe names free of secrets. Stop promotion on failure. A failed baseline calls for investigation before an upgrade. For a failed candidate, check which routes failed and whether the previous binary can read the current data before reverting.

Before a [server restart](#restart-on-the-same-volume), rehearse the two binaries on a disposable volume. Use `tests/smoke/layout-upgrade.py` for installations created by 0.29.1. The round trip below uses layout 2. Put [RustFS and `mc`](../README.md#tests) on PATH. The test signs in again on each version, checks both published apps, exercises a private attachment and repeats an idempotent mutation. It writes one JSON report.

```sh
python3 tests/smoke/with-rustfs.py python3 tests/smoke/upgrade.py ./previous/konae ./candidate/konae --report upgrade.json
python3 tests/smoke/with-rustfs.py python3 tests/smoke/traffic-restart.py ./candidate/konae --cycles 30 --report traffic.json
```

Release automation rehearses both Konae image architectures on Linux against the last published release before moving the tags. For a different installed version run `bash tests/smoke/rehearse-images.sh upgrade.json` on a disposable Linux Docker host with `PREVIOUS_IMAGE` and `CANDIDATE_IMAGE` set to full image references pinned by digest. The test uses host networking to reach loopback RustFS. The standalone Kernel image has no owner project API and uses the separate recovery tests.

### Update the editor independently

Run the Editor artifact workflow for a compatible UI. Unpack its trusted artifact outside the web root. On first installation set `KONAE_EDITOR_DIR` to a persistent directory and mount it into the container. Use the same path for each activation. A container that only has the embedded UI needs one replacement to adopt this layout.

```sh
python3 ops/install-editor.py ./dist /srv/konae/editor
```

The installer checks every file against the `editor-sha256.json` from the build, including modules that load on demand. Use a previous artifact with its inventory for rollback. Keep the original installer with any older artifact that lacks one. The installer stages immutable assets, versions the favicon and replaces the index last. It refuses to replace an existing asset with different bytes. Keep the previous artifact and run the same command with it to revert. Retain the assets for open tabs. Monitor disk usage before activation. Upgrade the API first if the new editor requires capabilities that the running Kernel lacks.

## Run operator commands

The operator commands on this page, such as `owner-code-create` and `restore`, are commands of these binaries. `bun run konae --` is a different program. It is the TypeScript CLI an app's author uses, and it directs operator commands to the server binary.

- Under `bun run dev:local`, the `konae` binary is `kernel-rs/target/debug/konae`. It runs with `KONAE_DATA_DIR=data/kernel-local`, the running server's data directory.
- Under Compose, it is `/usr/local/bin/konae` in the service named `kernel`, whose environment sets `KONAE_DATA_DIR=/data`. A command runs as `docker compose exec --user konae kernel konae <command>`.

Both server binaries reject unknown commands before starting a server. On a normal start they check that the port is available before opening installation storage. With [socket activation](#keep-http-connections-queued-during-an-upgrade), the supervisor already holds the socket.

The commands once named an owner a creator. An old name such as `creator-code-create` now prints `creator-code-create is now owner-code-create.` and exits with status 1. The old mail limit names are refused at startup, as [Environment variables](#environment-variables) says.

## Before a Kernel is reachable

The defaults suit one machine. Do these before another machine can reach the installation.

- **Set the setup key.** On `konae`, set `KONAE_SETUP_KEY` to a long random value. It creates the first owner and nothing else. Konae refuses to start on a non-loopback address while the setup key is unset or the development default. The `kernel` binary has no setup key.
- **Set the domain.** Set `KONAE_DOMAIN` to the installation's domain, such as `example.com`. Both binaries read it. Apps then answer under `example.com`, at `<slug>.example.com`, or at `<slug>-<six random characters>.example.com` when another app holds the slug. Path addresses answer at `example.com/p/<name>`. On `konae`, the editor and the owner's MCP answer at `app.example.com`.
- **Give apps their own domain, if you want.** To keep apps off the editor's domain, put them on a domain of their own. With `KONAE_DOMAIN=example.app` and `KONAE_PUBLIC_ORIGIN=https://app.example.com`, apps and path addresses answer under `example.app`. The editor and the owner's MCP stay at `app.example.com`. An app can then take `example.com` itself as its custom domain. konae.es runs this way, with konae.app for apps.
- **Put a proxy in front.** The proxy terminates TLS for the domain, for `*.<domain>` and for every custom domain, and forwards `Host` unchanged. The Kernel issues no certificate. `ops/nginx.local.conf` is the local stack's proxy, without TLS.
- **Trust the proxy.** List the proxy's address in `KONAE_TRUSTED_PROXIES`. Otherwise every visitor shares one rate-limit bucket.
- **Require verified email.** Set `KONAE_ACCOUNT_VERIFICATION=required` and a mail transport, so nobody holds an account for an email they did not prove. On `konae`, set `KONAE_MAIL_SECRET` as well.
- **Protect against bucket loss.** With synchronous S3 storage, set `KONAE_COPY_DIR` on another disk. For local storage, set `KONAE_COPY_DIR` or `KONAE_COPY_S3=1`, with `KONAE_COPY_SECRET` for S3. Keep the copy off the live volume.
- **Pick a home app.** To serve an app at the domain's root, give its path address the name `konae-home`. Without an app on that name, the root answers not found. [`examples/site`](../examples/site/README.md) is a home ready to publish, with the docs inside it.

## Data directory and copies

Each app is one app folder in the data directory. `kernel-rs/kernel/src/app_folders/layout.rs` names every path, and [the architecture](./architecture.md#the-app-folder) describes each file.

```text
<KONAE_DATA_DIR>/
├── konae.sqlite            # internal installation records
├── .s3-sqlite-cache-v1/    # closed SQLite images and receipts with installation storage
├── calls.sqlite            # legacy Calls rows awaiting migration
├── transfers/              # the bytes of unfinished MCP uploads and downloads
├── mail-key                # private fallback for kernel mail, created by kernel startup or app commands
└── apps/<id>/              # one app folder (ADR-0001)
    ├── konae.json          # name, visibility, Signup Policy, sign-in methods, contact email
    ├── app/                # the Capsule
    ├── dist/               # the Build Artifact the Deployment serves
    ├── data/               # database.sqlite, identity.sqlite, usage.sqlite, files/, secrets.sqlite
    └── .konae/             # the installation's part: the Deployment record, addresses, maintenance and backups
```

`konae.sqlite` holds installation mail, transfer records and App MCP grants. Konae also keeps owner accounts, admission, projects, conversations, credentials and audit records there. Each app keeps its own databases under `apps/<id>/data/`. The 64 MiB limit on a separate app identity database does not limit the shared installation database.

The data root may also hold these:

- `mailbox.jsonl`, with the development transport
- `files-store.json`, once the file store is recorded
- `.copy-state.json`, for the previous copy's file hashes, cached S3 manifests and the ETags of verified S3 objects
- `.copy-objects/`, for the encrypted S3 history objects of the previous copy
- `kernel.lock`, while a Kernel serves
- `.copy-staging/`, while a copy runs

Restore leaves the copy cache and attempt records on the original installation. [Who owns which store](./architecture.md#who-owns-which-store) says which of them an export carries.

Run `inventory` with the installation's server binary to classify a volume in read-only mode. `inventory --policy` shows what each writer persists and how restore treats it. See [Installation store inventory](./reference/store-inventory.md).


### Upgrade the internal database

Stop the old server and keep a copy of its data directory before starting the new binary. Startup holds the installation lock and consolidates `owners.sqlite`, `mcp.sqlite`, `mail.sqlite`, `transfers.sqlite` and `mcp-app-oauth.sqlite` before workers open them. There is no separate migration command.

Migration writes a temporary database, checks schema objects, row values, integrity and foreign keys, then installs `konae.sqlite`. It preserves the original databases. An interrupted migration restarts from those originals. A schema collision or unsupported version stops startup without replacing them.

If `konae.sqlite` already exists beside legacy databases, startup requires a completed migration record. It does not merge later changes from those legacy files or overwrite an unrelated destination. Preserve both if startup reports a conflict. After migration, sign in, inspect an existing project and conversation, then restart and repeat those reads before retiring the originals. On a standalone Kernel, sign in to an app and read a known row. Later writes go to `konae.sqlite`. Rolling back the binary requires a compatible backup from before the upgrade.

### Migrating the legacy queues

The Kernel does not convert `calls.sqlite` during startup. The operator stops the Kernel first, then runs these commands against a local copy of the installation data.

The first `queues preflight` reads installed records without upgrading app settings. It reports affected app IDs and whether their consumers are paused. Put those apps in maintenance, then run preflight again. Proceed only when `consumersPaused` is true.

Preflight also checks for a declaration for each pending Call in the current release, the supported `mail.sqlite` columns, and the key that opens every encrypted account link. It reports a short key fingerprint, never the key.

Legacy Calls did not retain their accepted declarations. Migration fixes the currently published declaration for each old job, matching the declaration the old worker would use at that moment. If the declaration is missing or the old job requires different behavior, drain it with the previous release before migrating. New jobs retain their declaration when accepted.

```sh
export KONAE_DATA_DIR=/path/to/local-installation-copy
export KONAE_QUEUE_CONSUMERS_PAUSED=1
./konae queues preflight
./kernel maintenance on --app <affected-id>
./konae queues preflight
./konae queues migrate
./konae queues rollback /path/printed/by/migrate
```

Stop every process that serves this data directory before the first command. Repeat the maintenance command for every app ID that preflight returns. The exclusive Kernel lock makes migration and rollback refuse while a serving Kernel runs.

`migrate` writes a checksummed backup of the queue and app databases before changing anything. It copies each Calls row transactionally and deletes its source only after the target commit, so interruption can resume without changing IDs or duplicating rows. It leaves `mail.sqlite` and all app files in place.

Rollback checks every backup checksum before it restores databases and sidecars. Use rollback before you resume writes, because it restores the database contents at backup time.

`mail.sqlite` is an ordinary SQLite database, not an encrypted database. Account links in `jobs.link_sealed` use AES-256-GCM with the job ID as associated data. The migration reads `KONAE_MAIL_SECRET`, then `KONAE_SETUP_KEY`, then the private `mail-key` fallback, and checks the ciphertext before proceeding. Keep the same installation key through migration. Never copy it into an app folder or export. If no key opens the old bytes, use the previous release and its original key to drain those messages. A replacement key cannot decrypt them.

### Installation storage in S3

Set `KONAE_DATA_DIR` and configure one private S3 bucket on a [store that enforces conditional writes](#stores-that-enforce-conditional-writes). The bucket holds confirmed installation and app state, saved drafts, published sources and uploads. Read `version` in `$KONAE_DATA_DIR/.s3-storage-enrollment` to identify the layout.

| Version | Published builds | Scheduled protection in this bucket |
| --- | --- | --- |
| 1, retained on upgrade | [Selected apps](#keep-exact-published-artifacts-in-installation-storage) | [Copies under `copies/`](#copies-in-the-bucket-of-an-earlier-installation) |
| 2, new or [converted](#move-an-installation-to-one-folder-per-app) | Every published app | [Restore points](#restore-points-in-the-bucket) that refer to existing objects |

In both layouts, SQLite runs on local disk. Each protected database has its own S3 confirmation record.

For a small write to the business database, a writer with a lease normally sends one conditional PUT. The [confirmation record](./adr/0018-s3-holds-the-confirmed-sqlite-history.md#keep-the-active-wal-tail-in-the-head) contains the latest WAL pages. Filling a segment or saving a large transaction requires extra requests. Up to eight eligible queued mutations can share one confirmation.

Existing buckets, copies and points need no conversion. During a slow WAL transfer the writer renews its lease on the last confirmed state. The new rows become durable when S3 accepts the final conditional update. If another Kernel takes over, the old writer cannot confirm the write.

Before switching back to the previous release, follow [Return to 0.31.0](#return-to-0310). Stopping the server leaves the latest WAL pages in S3.

The installation keeps the routing catalog, deadlines and shared services available. A request, an owner operation or due work can open an app. Its four stores have independent heads. S3 confirms protected writes before success is reported. Closing the app releases resources without deferring durability until shutdown.

After a clean idle close or shutdown, the Kernel can reuse closed SQLite images in `$KONAE_DATA_DIR/.s3-sqlite-cache-v1/`. Protect that directory like the app data. The images contain local SQLite data, including accounts and secrets. The Kernel authenticates each receipt, verifies the image hash and checks the current S3 head before opening. If only new WAL segments are needed it fetches those segments. A missing or invalid image, different snapshot or divergent history triggers recovery from S3. Without a verified remote head the app stays unavailable.

`KONAE_STORAGE_CACHE_BYTES` limits the total size of cached app databases, the cached copy of `konae.sqlite` and their receipts. The default is 20 GiB. Set it to `0` to discard closed images and recover from S3 on every wake. The least recently closed databases go first. Allow additional space for running apps, WAL files, builds, uploads, recovery staging and quarantine. This limit has no effect on a disk-only installation or a bucket used only for files or backups.

Keep the bucket credentials and encryption secret outside the local directory. The configuration snapshot includes `ftp.json`, `mcp-app-clients.json` and the optional `mail-key`. Supply the server's environment settings, provider credentials and the TLS certificate and key files separately on the replacement.

Choose the operation by the state you need. To recover the latest confirmed state after disk loss, start the server with the same bucket and secret. To go back to an earlier moment, run [Restore an earlier point](#restore-an-earlier-point).

Use the export command to move an app. Copying its sleeping folder directly may leave out its databases.

#### Keep exact published artifacts in installation storage

Layout 2 keeps the published build of every app in its folder, including after conversion.

On layout 1, you choose which builds to keep. Set `KONAE_STORAGE_PUBLISHED_BUILDS` to a comma-separated list of app IDs on the writer. Start with a synthetic app. Use `*` only after testing the storage and transfer costs. This affects new cuts for the selected apps. It does not scan or rebuild old publications on startup. A later cut that inherits an existing build reference keeps recording the publication even after removal from the list. Keep the bucket private and protect access to server bundles as you would protect application sources.

A cut records the verified web manifest, its static digest and the server artifact digest. The writer confirms each changed object before the publication. Readers check the published cut against the installation catalog. If the local build is absent, a dynamic request verifies the publication and opens SQLite without downloading the static tree. Functions require the server bundle. A private page checks its session before fetching the requested asset. Export and backup before import assemble the complete verified build in a temporary directory. Legacy publications still need the rebuild procedure. Preserve source files, dependencies and independent copies. A split historical copy that omits builds can still require reconstruction. Keep objects referenced by active and historical cuts. Do not apply age-based expiration to the storage prefix.

While the app sleeps, the Kernel can serve public HTML, CSS, JS, PNG, JPG, WebP and WOFF2 on the primary hostname. It reads the verified manifest and the requested file. An unchanged ETag or a HEAD request can skip the file when the manifest supplies enough metadata. Older manifests support GET and may need a file read for HEAD. SEO can require the HTML body to compute the response. Functions, HTTP actions, private apps, aliases and document navigations with cookies follow the regular route. The Kernel holds anonymous page counts in a bounded memory queue until the app opens. A clean shutdown saves pending counts in the installation database. Startup takes them once for the same publication revision without opening the app. A crash can lose unflushed counts. It admits up to six asset downloads per app and 32 per installation. SQL uses a separate pool.

#### Check storage pressure

Set `KONAE_STORAGE_RESERVE_BYTES` to a minimum free-space target. The default is zero. When opening the SQLite cache or adding a closed image, Konae evicts the oldest closed images until the target is met or the cache is empty. This cannot free active databases, backups or quarantine folders.

Run `python3 ops/storage-budget.py "$KONAE_DATA_DIR" limits.json` outside the restart path. Schedule it separately on the operator host. An example file follows.

```json
{"freeBytes":1073741824,"freeInodes":10000,"quarantine":2147483648,"journals":536870912}
```

The two free-space values are minima. Use `maxAppBytes` for the largest live app directory and `maxAppSQLiteBytes` for the largest per-app sum of live databases and journals. The report omits app names. The global `closedSQLite` limit covers the separate cache. The rest are maxima for allocated disk bytes. The command reports hard links once, skips symlinks and exits nonzero for an incomplete walk or exceeded budget. Set thresholds from the volume size and the largest expected staging operation.

When the Kernel recovers a database or an app from the bucket, it sets the local copy aside in a `.s3-*-quarantine` folder. At startup it removes the ones that are more than 30 days old, and the staging folders of recoveries that stopped halfway. The bucket holds the confirmed data, so you can also remove a quarantine yourself once you no longer need to look at it.

#### Restart on the same volume

Send `SIGTERM` and let the old process exit before starting its replacement. Keep the same data directory and storage settings. The Kernel drains requests and Usage, closes up to four apps at once and saves a verified copy of `konae.sqlite` last. The original stays in place for offline commands. With a process-owned port, new connections can fail during the change. To queue them, keep the listener open outside the server process.

A clean restart checks the installation head in S3. If it matches the receipt, startup can skip downloading the installation history and the sources of published apps with existing folders and builds. Each installed app checks its own heads, file index, permissions, schema and build when opened. The Kernel leaves uploads in S3. A missing or corrupt upload fails when requested. A full restore can recover its bytes from the confirmed package. Editing a draft reads its confirmed sources. The first upgrade from a version without installation receipts replays SQLite from S3. The Kernel can still reuse a verified installed publication, even with the SQLite cache disabled.

An idle wake preserves app sessions. Across a restart, app users stay signed in only when the installation and identity receipts match the same sequence of clean shutdowns and their exact S3 heads. A crash, a missing receipt or a failed check requires a new sign-in. Restart still retires one-time links. Historical restore keeps its own sign-out rules.

If the installed database matches the authenticated image, the cache retains the previous closed copy. After a crash the Kernel can apply only the newer WAL segments to that copy. A changed snapshot, a missing cache entry or a failed integrity check requires full SQLite recovery.

#### Keep HTTP connections queued during an upgrade

On a Unix host, a supervisor can hold a listening TCP socket while Konae drains and restarts. The kernel queues new connections until the replacement accepts them. The old process completes admitted requests and releases the volume lock first. A full queue, client timeout or failed startup can still cause errors. An established stream cannot move between processes. FTPS and SMTP use separate listeners.

For a native `konae.service` behind a local TLS proxy, the repository includes [konae.socket](../ops/systemd/konae.socket) and a [service drop-in](../ops/systemd/konae.service.d/listener.conf). The example uses one listener on `127.0.0.1:8787`. Check the address against the proxy and the service environment. A container needs a launcher that passes the open descriptor to the binary. Publishing a container port alone does not pass it.

Use a fresh connection from the proxy to Konae for each request. A reused connection can send a POST to the retiring process and return a 502 when that process closes it. Do not retry a write automatically. In Caddy, apply this setting only to the Konae upstream.

```caddyfile
reverse_proxy 127.0.0.1:8787 {
    transport http {
        keepalive off
    }
}
```

The service drop-in allows 15 starts in ten seconds. systemd counts planned restarts too. If the service hits its start limit, systemd can stop the socket and refuse new connections. Check both units after a failed restart.

Switching an existing process-owned port to the socket unit takes one stop. First install a binary that supports `KONAE_LISTEN_FD`. Run these commands from the repository root on the service host with administrator privileges.

```sh
install -Dm644 ops/systemd/konae.socket /etc/systemd/system/konae.socket
install -Dm644 ops/systemd/konae.service.d/listener.conf /etc/systemd/system/konae.service.d/listener.conf
systemctl daemon-reload
systemctl stop konae.service
systemctl enable --now konae.socket
systemctl start konae.service
curl -fsS http://127.0.0.1:8787/_konae/health
```

For later upgrades, stage the new binary before running `systemctl restart konae.service`. Leave `konae.socket` running. Check health and request an app page through the proxy. For offline maintenance stop both units so incoming traffic cannot restart the service.

#### Enable installation storage

1. Stop the server. Preserve the data directory and any existing file or copy destinations. If you already use `KONAE_DURABILITY_*`, follow [Convert legacy app recovery](#convert-legacy-app-recovery). Migrate any legacy Calls rows before enrolling the installation. [Queue migration](#migrating-the-legacy-queues)
2. Set `KONAE_STORAGE_SECRET` and the [bucket connection settings](#environment-variables). Set `KONAE_STORAGE_BOOTSTRAP=1` for the first start. Bootstrap creates a new recovery point. If it refuses missing published sources or a different file destination, resolve that refusal before continuing.
3. Check that the server starts, then remove `KONAE_STORAGE_BOOTSTRAP` from its configuration. If startup reports an ambiguous result, try recovery with bootstrap unset and the same bucket and secret before retrying bootstrap.

An enrolled directory requires its original bucket settings. `KONAE_S3_*` and `KONAE_COPY_S3_*` configure the file and copy stores for installations that keep their authoritative state on disk.

#### Upgrade app head ownership

Stop older Kernels before starting the updated version against the same
bucket. During the first start, an older head may still have a live lease.
Retry after that lease expires. Keep the data directory's `kernel.lock`
on the original volume so a restart retains its node identity. A replacement
volume receives its own identity. Stop the current version completely
before rolling back to a version with unconditional startup takeover.

#### Stores that enforce conditional writes

Each database has a `head` object in the bucket. A Kernel replaces it only if no other Kernel has changed it, using `If-Match` and `If-None-Match`. On a store that ignores those headers, a replaced Kernel can overwrite saves that the new one already confirmed.

Before opening databases in installation storage or `KONAE_DURABILITY_*` app recovery, the Kernel tries conflicting writes on a temporary object under `installation/condition-probes/` or the equivalent folder of the older layout. If the store accepts a write that it had to reject, the Kernel exits with this error and leaves the installation unchanged:

```text
The S3 store of bucket konae accepted a conditional write that it had to reject.
```

The check does not run for `disk-async`, for separate copy targets or for a bucket that only holds files.

| Store | Version tested | Result |
| --- | --- | --- |
| MinIO | 2025-09-07 | Starts |
| RustFS | Image `ed9210d6411d` | Starts |
| SeaweedFS | 4.59 | Starts |
| Versity Gateway on a local folder | 1.12.0 | Starts |
| Garage | 2.4.1 | Refused. It replaces the object in both cases. |

The check cannot prove that a store is safe in every failure. Test other stores before you keep data in them.

If the Kernel exits because it could not check the bucket, read the cause below that line. The store may be unreachable or limiting requests, or the credentials may not allow reading, writing and deleting objects in that folder.

If the Kernel refuses a store that already holds your installation:

1. Leave the Kernel stopped. Keep the bucket and the data directory.
2. Copy every object, with its key and metadata, to a new private bucket on a store that enforces conditional writes.
3. Point the settings at the new bucket and keep the same encryption secret.
   - For installation storage, change `KONAE_STORAGE_S3_*` and start on an empty `KONAE_DATA_DIR` with `KONAE_STORAGE_BOOTSTRAP` unset. The original directory stays bound to the original bucket.
   - For `KONAE_DURABILITY_*`, change `KONAE_DURABILITY_S3_*` and start on the original `KONAE_DATA_DIR` with `KONAE_DURABILITY_BOOTSTRAP` unset. That bucket holds one app. The accounts of the owners and the other apps are only in that directory.
4. If an app waits for its published build, [rebuild the publication](#rebuild-a-recovered-publication).
5. Check a known row and a private file before routing traffic.

#### Recover the latest confirmed state

1. Stop the original server before starting the replacement. It can still serve reads from a recently verified local database.
2. On the replacement, point `KONAE_DATA_DIR` at an empty directory. Use the same bucket, credentials and encryption secret. Leave `KONAE_STORAGE_BOOTSTRAP` unset.
3. Start the server normally. It claims the installation database lease immediately. A replacement volume can read a verified app database before it can write to it. If the previous volume still holds an app lease, wait for release or expiry before retrying that write. See [Writer leases in S3](#writer-leases-in-s3).
4. If an app is waiting for its published build, [rebuild the publication](#rebuild-a-recovered-publication).
5. Before routing traffic, sign in to each app and check a known row and a private file. On Konae, also inspect projects, saved drafts and conversations.

[ADR-0018](./adr/0018-s3-holds-the-confirmed-sqlite-history.md) explains how the Kernel verifies a recovered image before serving it.

#### Convert legacy app recovery

Stop the server. Keep the original `KONAE_DURABILITY_*` settings and configured file and copy destinations, with `KONAE_DURABILITY_BOOTSTRAP` unset. Do not set `KONAE_STORAGE_*` yet. Run `konae storage-convert`, or `kernel storage-convert` for the standalone binary.

The command retains the original app repository, bucket and encryption secret. It copies configured files and historical copies and reads back the destinations before confirming conversion. It preserves the originals. After success, replace `KONAE_DURABILITY_*` with the equivalent `KONAE_STORAGE_*` connection settings and secret, leave bootstrap unset and start the server. The two configurations cannot be combined. If conversion is interrupted, rerun the command with its original settings and directory.

#### Move an installation to one folder per app

Check the [layout version](#installation-storage-in-s3) first. Only layout 1 needs this conversion to [one folder per app](./adr/0027-each-app-has-one-folder-in-the-bucket.md).

```mermaid
flowchart TB
  A["Stop layout 1"] -->|stage-s3| B["Archive the staged volume"]
  B -->|to-s3| C["Start layout 2<br/>Verify recovery"]
  C --> D{"Keep rollback?"}
  D -->|Yes| E["Keep layout 1<br/>offline"]
  D -->|No| F["Stop and review<br/>the retirement list"]
  F -->|Confirm digest| G["Retire layout 1"]
```

The first two commands leave layout 1 intact. Keep the old service stopped because the two layouts do not exchange writes. Only [retire with confirmation](#delete-layout-1) removes the old objects. A rollback to the old volume loses changes made on layout 2.

You need free disk space for one full copy of the installation at each step, and two if you archive the staged directory on the same disk. The standalone `kernel` binary runs the same commands.

1. Start 0.30 on the current volume, check the apps and stop it. This finishes any import, publication or restore that was interrupted. `stage-s3` refuses while one is pending.
2. With Konae stopped, keep the storage settings and leave `KONAE_STORAGE_BOOTSTRAP` unset. Stage into an empty directory outside the data directory.

   ```sh
   konae storage-migrate stage-s3 /new-volume
   ```

   The command reads the bucket and writes nothing to it. The new directory gets every app with its rows, accounts, usage, secrets, sources, build and uploads. It also gets unpublished projects, owner backups, the installation's configuration and the data of projects that 0.30 deleted. Every object is checked against the digest that the bucket confirmed.

   It prints JSON. `localOnly` names what it copied from the old volume because the bucket never had it: `email-intake.json`, `certs/`, the secrets of unpublished projects, the backups that the bucket does not list and the folders under `deleted/`. They stay local after the conversion, so an empty disk does not bring them back. `leftBehind` names those whose app is not in the installation. `skippedProjects` names deleted projects that the bucket does not have in full.
3. Copy the staged directory before you continue. `to-s3` changes it.

   ```sh
   cp -a /new-volume /new-volume-archive
   ```

4. Point `KONAE_DATA_DIR` at the staged directory and convert.

   ```sh
   KONAE_DATA_DIR=/new-volume KONAE_STORAGE_BOOTSTRAP=1 konae storage-migrate to-s3
   ```

   It refuses if the old installation wrote to the bucket after step 2. In that case stage again. Run one conversion at a time.
5. Stop and disable the old service, and rename the old volume. Konae 0.29.1 cannot know that the installation moved. It would start there and accept writes that layout 2 never gets. If an app uses Functions, move `.konae/wasm-cache` from the old volume to the new one. Without it, the first visitor of each of those apps waits about a minute for every Function while it compiles again.
6. Unset `KONAE_STORAGE_BOOTSTRAP` and start Konae with `KONAE_DATA_DIR` on the directory that `to-s3` converted. If `to-s3` was interrupted, first wait for `KONAE_STORAGE_LEASE_SECONDS` to pass. App users have to sign in again once, on this directory and on an empty one. Links in emails sent before the move stop working too, for invitations, passwords and address confirmation. The owner can send them again. The next scheduled round writes the first [restore point](#restore-points-in-the-bucket) of every app.
7. Check the result from the bucket alone. Stop Konae, start it with an empty data directory and check a known row, a private file, an account, an owner backup and an unpublished project in each app that has them.

Keep the old volume until you retire layout 1. Konae 0.30 refuses to start on it while the bucket has layout 2.

In a container, run each command in a new container of the same image, not with `exec` in the running one. Use the network, the environment files and the mounts of the service, and stop the service first. The entrypoint adds `konae`, so pass only `storage-migrate` and its arguments. Mount the new directory from the host and make it writable by uid 10001.

```sh
install -d -m 0700 -o 10001 -g 10001 /srv/konae-new
podman run --rm --network <network> --env-file <file> \
  -v /srv/konae:/data -v /srv/konae-new:/new \
  ghcr.io/danibram/konae:<version> storage-migrate stage-s3 /new
cp -a /srv/konae-new /srv/konae-new-archive
podman run --rm --network <network> --env-file <file> \
  -v /srv/konae-new:/data -e KONAE_DATA_DIR=/data -e KONAE_STORAGE_BOOTSTRAP=1 \
  ghcr.io/danibram/konae:<version> storage-migrate to-s3
```

If a command stops partway through, check which step it reached. Once layout 2 has its installation head, 0.30 refuses the old volume. A partially completed `retire` may already have removed layout 1 objects.

| Interrupted | What to do |
| --- | --- |
| `stage-s3` | Run it again into another empty directory. Delete the unfinished one. |
| `to-s3` while it uploads files, deleted projects or owner backups | Run it again on the same directory. |
| `to-s3` while it stores the apps | It says that the directory changed. Run it on a copy of the archive from step 3. It deletes what the interrupted attempt left under `installation/` and `apps/`. |
| `to-s3` after it stored the installation | Run it again on the same directory. It only removes its own marks. |
| `retire` | Run it again without `--confirm` and confirm the new digest. |

To go back before you retire layout 1, stop Konae and start the previous version on the old volume. Layout 1 does not have what was written after the conversion. To start 0.30 there, or to convert again, first delete `installation/` and `apps/` from the bucket.

##### Delete layout 1

Do this once the converted installation has worked for as long as you want to be able to go back. Stop Konae and run the command on the volume in use.

```sh
konae storage-migrate retire
```

Without `--confirm` it deletes nothing. It reads all of layout 2 from the bucket into a temporary folder of the data directory, checks it and prints JSON. It needs a restore point that has every published app, so wait for the first round after the conversion. Points take the place of layout 1 as the way back. Run `konae restore --verify-only --copy <point>` first to read one in full.

| Field | Meaning |
| --- | --- |
| `delete` | Objects and bytes to delete, for databases and for uploads |
| `databases` | Each database found in layout 1. `converted` is false if the conversion did not read it. |
| `deletedApps` | Deleted apps whose databases are not in layout 2. They are apps that 0.29.1 or earlier deleted, which left the databases behind. Retiring deletes them. |
| `unknown` | Databases that the conversion did not read and that belong to no app in `deletedApps`, such as the `skippedProjects` of `stage-s3`. They stay. |
| `kept` | Objects that stay, by top folder |
| `restorePoint` | The newest restore point |
| `digest` | Identifies the exact list of keys and ETags to delete |

Review `deletedApps`, `unknown` and `kept`. If you do not need a database under `unknown`, delete the objects under `sqlite-wal/v1/<id>/` with an S3 client. Before you confirm, write one complete copy outside the bucket with `konae restore --export <folder>`. Then pass the digest.

```sh
konae storage-migrate retire --confirm <digest>
```

The command makes the same list again and refuses if its digest differs. It also refuses if layout 2 does not read back complete, or if layout 1 has writes that the conversion did not see. It deletes the listed databases under `sqlite-wal/v1/` and the uploads that the conversion copied, also the ones that `files-place` had named. Scheduled copies, `.konae/`, layout 2 and any key it does not recognize stay in the bucket.

If you used `files-place`, `.konae/files/` still has the list of names. Nothing reads it after `retire` finishes, so you can delete it then.

The data of a project that 0.30 deleted moves to its folder in layout 2 and stays there. A project deleted before its first publication finished is only in the `deleted/` folder of the volume.

After the conversion the Kernel writes restore points in place of copies under `copies/`, and it no longer removes old ones there. Delete that folder yourself when you no longer need a state from before the conversion. A repository under `copies-v3/` keeps receiving copies while `KONAE_COPY_V3_S3` is set.

In a bucket with versioning, deleted objects take space until a lifecycle rule removes their noncurrent versions.

A scheduled copy made before the conversion still restores, before and after `retire`. Name it with `konae restore --from s3://<bucket>/copies/ --copy <id>`. Copies have no builds. An app keeps the build on the volume if it is the one of the copy, and otherwise waits until you [rebuild it](#rebuild-a-recovered-publication). If the installation's configuration changed after the copy, the restore keeps the current one and says so. It refuses a copy that contains an app of `deletedApps`, because layout 2 has no history for that app.

#### Rebuild a recovered publication

Recovery keeps drafts separate from published sources. If the confirmed point references [stored build artifacts](#keep-exact-published-artifacts-in-installation-storage), the Kernel can reinstall the original bytes. Use this procedure when the app is waiting for a build and has no usable artifacts. Stop the server and extract the published sources into a new folder.

```sh
kernel rebuild --app <id> --sources-out /tmp/published-app
```

If the Capsule uses npm packages, install them in the extracted folder's `app/` directory as you would for a normal build. From a Konae source checkout, build the folder and install the artifacts.

```sh
bun run konae -- build --dir /tmp/published-app
kernel rebuild --app <id> --folder /tmp/published-app
```

Use the `konae` server binary in place of `kernel` for a Konae installation. Keep the same data directory and storage settings for both rebuild commands. The build may have different bytes from the original build. Rebuild checks the source version and function declarations. It keeps the artifact version when the web and server files match their recorded digests. A different build gets a new artifact version. Neither case applies schema changes or replaces rows or the draft. A later restart retains the local build only when it matches the recovered publication and passes its hash checks.

After restarting, open the published page, sign in with a recovered app account and check its rows and private files. If the publication declares Functions, call an authenticated Function and read back its result. For a write with an idempotency key, repeat the request with the same key and verify the row changed once.

#### Configuration and historical copies

To change the captured installation configuration, stop the server and edit its files. Run `konae storage-config-save` or `kernel storage-config-save` with bootstrap unset. The command confirms and reads back the new snapshot. Restart the server to apply it. Recovery reads the confirmed snapshot, so on its own a local edit is lost on restart.

To rewind the installation, use a [restore point](#restore-an-earlier-point) on layout 2 or an [earlier S3 copy](#restore-an-earlier-s3-copy) on layout 1.

#### How protected writes are confirmed

The Kernel acknowledges protected app writes after S3 confirms them. When several browser or runtime MCP SQL mutations wait for the same app's writer, the Kernel can publish up to eight together. Each Action has its own SQLite transaction and result. A lone mutation starts as soon as the writer is available. The group excludes mutations that declare a Signal, notice, document issue or subscription.

The Kernel splits the write-ahead log at transaction boundaries to fit the 64 MiB segment limit. After a lost response, check the app before retrying. Any commit already recorded in S3 can reappear after recovery. For a retriable mutation, design its SQL around a unique operation ID supplied by the caller.

Recovery retires queued deliveries whose outcome is unknown. Check the recipient service before replacing an uncertain delivery. See [Recovery verification and limits](./adr/0018-s3-holds-the-confirmed-sqlite-history.md).

#### Writer leases in S3

Each protected database has one writer. Set `KONAE_STORAGE_LEASE_SECONDS` to a value from 15 to 300 seconds. The default is 15 seconds.

With `KONAE_STORAGE_*`, each app database claims its own lease on demand. A write publishes the new S3 head with `If-Match` and extends the lease. A small write after a pause claims the expired lease in that same request. Long writes and snapshots can renew it while active. A clean close releases the lease. After a crash, only a Kernel holding the same volume lock and node identity can reclaim a live app lease. A replacement volume must wait for release or expiry.

Protected app reads can reuse a verified head for `KONAE_STORAGE_REVALIDATE_SECONDS`, five seconds by default. Once that window expires, the next read checks S3. If the check fails, the Kernel refuses the read. If the confirmed image changed, the Kernel must recover it before serving new reads. A longer window lets pages load through a longer S3 stall, but delays detecting another writer. A write that changes a row always waits for S3. See [app database ownership](./adr/0018-s3-holds-the-confirmed-sqlite-history.md#claim-each-database-head-on-write).

The installation database checks its exact head and ETag. Reads share that check for `KONAE_STORAGE_REVALIDATE_SECONDS`, even after the lease expires. A read never extends the lease, and the next write reclaims it. A background worker checks whether a snapshot is due. It sends no periodic lease renewals. The [legacy single-app writer](./app-recovery.md) and offline maintenance commands still renew active leases.

| Situation | What happens |
| --- | --- |
| Normal server startup | The new Kernel claims the lease immediately. It uses `If-Match` to advance the writer epoch on the current S3 record, also called the head. |
| Offline maintenance | Stop the server first. An idle server can lose its expired installation lease to another process. If `restore`, `rebuild`, `storage-config-save` or `storage-convert` reports an active lease, wait for it to expire before retrying. |
| Read request | The Kernel checks S3 when the read window ends. Legacy writers check when two seconds or less remain. |
| S3 outage | Writes need S3 confirmation. When the verified read window ends, affected requests return HTTP 503. |
| S3 recovers with the same head | The Kernel automatically reclaims the lease with `If-Match` and resumes serving the database. |
| Another Kernel has replaced the head | The old Kernel permanently stops serving that database. It cannot reclaim the new writer's lease. |

If SQLite commits but S3 confirmation fails, the Kernel blocks the affected database. For an ordinary single-database write under `KONAE_STORAGE_*`, the next request can trigger recovery. The worker also tries after two seconds, then backs off from one to sixteen seconds between failed attempts. It restores only the history confirmed in S3. Check the result before resubmitting a mutation.

A password login, session check or plain SQL action on an open app can proceed when Usage or secrets fail. These requests still need the installation, app data and identity. Cold opens, copies, imports and actions with side effects can require all four app stores. If S3 does not confirm a transaction across attached databases, each database returns to its own confirmed history, as after a restart. An account email can then be missing while its account exists, so request it again.

### Scheduled copies

Check `copies.targets` in [copy health](#copy-health). The `points` target keeps references in the live bucket. The `s3` and `directory` targets store copies with their own bytes. [Block copies](./reference/block-copies.md) use separate v3 repositories.

#### Restore points in the bucket

Layout 2 keeps restore points beside the data. A point keeps a reference to the complete WAL segment at capture time. Each round checks open apps, apps opened since the last round and projects whose sources or publication changed. The Kernel skips unchanged sleeping apps. It writes a point only when the recorded state changes. A round runs every hour by default. Set `KONAE_COPY_INTERVAL_SECONDS` to change the interval.

The Kernel keeps the newest installation point. When another replaces it, the old point stays for 48 hours, or 30 days if it was the last of its UTC day. App points get one extra day. [Project deletion](./reference/projects-and-releases.md#delete-a-project) retains the final data even after the points expire. Health reports the target `points`.

A sweep then removes the objects that neither the current data nor a kept point can reach. It waits `KONAE_STORAGE_SWEEP_SECONDS`, one day by default, between finding an unused object and removing it, and it removes nothing from a folder where a needed object is missing. The log names what each sweep removed. Set the variable to `0` to keep every object, or to 3600 or more. Do not add an expiration rule to the bucket and do not remove objects by hand, because an old object can still be part of the newest state.

Points protect from a mistake in the data. They do not protect from losing the bucket. To keep a copy elsewhere, set `KONAE_COPY_DIR` to a folder on another disk, or write a point to a folder when you want one. The export only reads, so the server can keep running.

```sh
konae restore --list
konae restore --export /mnt/archive
```

The export is a complete directory copy, without encryption. Protect the folder like the data directory. [Restore](#restore) reads it with `--from /mnt/archive`.

[Why a point copies nothing](./adr/0028-a-restore-point-names-what-the-bucket-already-holds.md)

#### Copies in the bucket of an earlier installation

An installation with the layout of 0.29 schedules copies in its bucket. A copy captures an enrolled app's four confirmed S3 heads under a short app lock, then verifies their referenced objects after releasing that lock. The app can remain asleep.

History objects never change, so each copy keeps them, still encrypted, in `.copy-objects/`. The next copy reads the current heads from S3 and downloads only the objects it does not have. The folder takes about as much space as the confirmed history of all apps. Failed copies can add to it until one succeeds. New objects use at most half of the free space, and the Kernel empties the folder when less than twice its size is free. It is disposable and copies exclude it. Recovery never reads it.

After a failed copy, the Kernel retries that destination one minute after the failure, then five minutes after the next failure, then every fifteen minutes. A shorter configured interval caps these delays. The worker runs one job at a time and saves each destination's failure count across restarts. A success returns that destination to its usual schedule.

#### Copies to other destinations

On `SIGTERM`, the Kernel stops scheduling new copies and waits for active copies and disk replication to finish. A slow S3 request can delay shutdown. If you force the process to exit, [check for abandoned reservations](./recovery-drill.md#recover-from-a-stuck-reservation) before restoring a v3 copy.

A configured v3 target publishes both a combined point and split points. The signed split installation point names the exact app points it requires. A failed app prevents completion of that split installation point even if other apps completed. Older split manifests without this mapping use the latest eligible app point at or before the cut.

For local storage, set `KONAE_COPY_DIR`, `KONAE_COPY_S3=1` or both to copy the data directory off the volume. A copy runs every hour by default.

1. The Kernel pauses writers while it opens SQLite snapshot readers and stages files that can change in place.
2. It lets writers resume, then copies and compacts the SQLite images from that point.
3. It publishes the verified files and writes `manifest.json` with the size and SHA-256 of each file.

[How a copy admits writers](./reference/store-inventory.md#how-a-copy-admits-writers)

A directory copy appears under its final name only when it is complete. An S3 copy is complete once its manifest is uploaded.

The Kernel keeps the 24 newest copies, and the newest copy of each day for 30 days, on each target. It stages each copy under `.copy-staging/` in the data directory, so the volume needs room for one more copy.

Directory copies stay complete folders. The Kernel hard-links unchanged files to the preceding copy when it can, and writes a separate file when linking fails.

S3 copies can refer to file objects stored under an earlier copy ID. Restore reads each object from its recorded home copy and checks it against the current signed manifest. A home copy's manifest may expire while its objects remain in use.

Do not delete S3 copy objects by hand. Removing an object that a retained manifest names makes that copy unrestorable. Pruning removes expired manifests first. Then it deletes only objects that no retained manifest references. It keeps an object's group, even when that group has no manifest, if a retained manifest still names an object there.

### What a copy checks

These checks apply to copies that store their own bytes. The `points` target records references separately and skips the weekly full read. To test a point, run [restore with `--verify-only`](#restore-an-earlier-point).

The Kernel reads each blob the captured file index names. It checks the store inventory, the number of bytes read and the SHA-256 recorded at upload or import.

Older indexes carry only a size. For those files the Kernel compares the bytes with the previous copy cache, and with the preceding manifest on each target when available. The first capture without a recorded hash sets a baseline. It cannot detect a same-size substitution that predates that baseline.

Removing an entry before capture excludes the blob, even if its bytes still await deletion.

Before publishing, the Kernel checks each directory file. On an S3 target it uploads only changed files and downloads each one to check its bytes. An encrypted target also has to decrypt each object. For a file that an earlier copy stored and checked, it compares the object's current ETag with the one it recorded. A missing object fails the copy. A different ETag makes the Kernel download the object and check its bytes.

Once a week, a copy to each target downloads the whole confirmed history again, and an S3 copy also downloads every stored object. `lastFullCheckAt` records it. Only this full read finds a history object that S3 lost or damaged after a copy kept it, or stored bytes that the provider damaged. Budget for one full read of the history per target and one of the S3 target a week. A missing `.copy-state.json` also makes the next S3 copy download every stored object.

A v3 S3 target still downloads its previous app point before it reuses it. The writer checks the final manifest against the reader's 4 MiB limit, including S3 references, encryption fields and the signature.

### Copy health

A copy failure leaves the Kernel serving. Read `copies.targets` on `/_konae/health` for the result on each target. Dates use Unix milliseconds.

| Field | Meaning |
| --- | --- |
| `lastAttemptAt`, `inProgress`, `lastError` | Start of the latest attempt, whether the worker is still running it, and the last recorded error. A restart reports an interrupted attempt. |
| `lastCopyId`, `lastCutAt`, `lastSuccessAt` | ID, start and completion of the last successful round. On `points` a round with no changes can succeed without writing a point. Use `konae restore --list` for stored IDs. |
| `lastFullCheckAt` | Last copy that downloaded and checked the whole confirmed history and, on an S3 target, every stored object. |
| `cutAgeMs`, `stale`, `alert` | Health measures age at request time. It alerts when there is no recorded complete point or its cut is older than the copy interval plus five minutes. An hourly copy goes stale after 65 minutes, including upload time. |
| `lastVerifiedRestoreAt`, `lastVerifiedRestoreCopyId` | Completion time and point of the last restore that checked the files and SQLite databases, installed the copy and applied the revocation record. Both fields are null until a receipt is available. |

In [disk-async mode](./disk-async.md#observe-and-restore), read `diskReplica` instead of `copies.targets`. It reports `state`, `scope`, `lastCutAgeSeconds`, `failures`, `freeBytes` and `retentionPending`. In other modes it is null.

The top-level `copies.alert` includes each target's alert. With no targets, `copies.targets` is empty. Keep the status directory across restarts. A directory path, or an S3 endpoint, bucket and prefix, identifies each target. On upgrade, the first attempt starts the record for that target.

A restore writes its receipt under `KONAE_COPY_HEALTH_DIR`, which defaults to `.copy-health/` in the restored data directory. A drill may read its copy with read-only credentials.

To report the drill on the running Kernel, copy the new `*.restore.json` receipt into its status directory. Or give both commands the same operator-controlled status directory. Use the same absolute directory path or S3 address in both environments. A failed restore, or a restore held in maintenance, leaves the last verified result in place.

### Copies, exports and drills

- A copy moves an installation. To move one app, export it and import it. See [Export and import an app](./reference/export-and-import.md#export-and-import-an-app).
- Operators can rehearse a retained restore with a post-cut revocation on an isolated host. See [Rehearse loss of the installation volume](./recovery-drill.md).
- For an upgrade with legacy Calls or pending notices, stop the server and follow the [queue migration procedure](#migrating-the-legacy-queues). Set `KONAE_QUEUE_CONSUMERS_PAUSED` to `1` for the offline queue commands.

### Verify internal backups

An installation copy includes each app's internal backup records. A manual backup has a database beside its record. An import backup has a directory named by its ID.

For data, the Kernel copies the database, identity, usage and file archive the record covers. For saved sources, it copies `sources.json`. A module can be off, so a data backup can hold fewer files. The Kernel checks their combined length against `sizeBytes`. It writes a zero-byte `.empty-data` entry for an empty data snapshot.

A missing folder, a missing required file, an unexpected size or an unreadable record stops the capture before either target gets a manifest.

Earlier installation copies could include a record but omit its directory. Check all retained manifests on each target with a read-only account. Both server binaries accept the command. The optional `--copy` selects one ID. Keep the report in a directory only the recovery operator can read.

```sh
umask 077
konae verify-history --from /mnt/copies > directory-history.jsonl
konae verify-history --from s3://konae/copies/ --copy "$copy_id" > s3-history.jsonl
```

Each JSON line names the installation copy. Each internal backup entry names the app, backup ID and scope, and one of these results:

- `recovered` means the verifier read the recorded contents and checked their sizes and SHA-256 hashes against the manifest.
- `missing` identifies omitted or missing payload.
- `unchecked` means the verifier could not establish integrity, for example after a read error, a wrong key or a checksum failure. A manifest the verifier cannot open gets a copy-level `unchecked`.

Any of these failures gives the command a nonzero exit status. `currentApp` stays `unchecked`, because this command reads only history. Use a restore drill to check the app.

If an old copy omitted payload, `restore` reports the affected app, backup ID and scope when it installs the app's current state. The incomplete internal backup cannot be applied. If the manifest listed a file whose bytes are now missing or damaged, the installation restore fails its file check.

To repair the history:

1. **Preserve the evidence.** Keep the original copy, its report and any S3 objects its manifest references. Within the installation's recovery perimeter, take a read-only snapshot of the surviving source. Preserve the matching records and their components in restricted storage, under a separate credential and failure domain. They can contain account data and private uploads. Keep the revocation record with the installation recovery material.
2. **Recover into an isolated volume.** Restore the old installation into an isolated, empty volume. With the Kernel stopped, compare the app ID, backup ID and original record bytes on both sides. Recover only the files declared for that backup into its directory on the isolated volume. Keep the provenance and checksums of the recovered files. Older internal records have only a total size. If the source or its provenance is unavailable, record the history as missing or unchecked.
3. **Copy and check the repaired installation.** Use a separate copy destination for the isolated installation. Record both the original copy ID and the new `lastCopyId` from health. Run `verify-history` on the new point, restore it into a second empty volume and sign in again. In Konae, use the owner's `database_execute` with `list-backups`, then `restore-backup` with the selected `backupId`. Read back the rows, a private file as its owner, and the saved files with `project_sources_read`. Restoring sources writes their contents as a new source revision. Keep these results with the two copy IDs.

### Restore

If the live data directory was authoritative, restore its copy into an empty directory, then start the server. If you use `KONAE_STORAGE_*`, follow [Recover the latest confirmed state](#recover-the-latest-confirmed-state) for disk loss, or [Restore an earlier point](#restore-an-earlier-point) to go back in time. An installation with the layout of 0.29 uses [Restore an earlier S3 copy](#restore-an-earlier-s3-copy) for that.

```sh
KONAE_DATA_DIR=/data konae restore --from /mnt/copies
KONAE_DATA_DIR=/data konae restore --from s3://konae/copies/ --copy 2026-11-06T14-00-00.000Z
```

Run `kernel restore` the same way on an installation of the `kernel` binary.

- Restoring from `s3://` reads the dedicated `KONAE_COPY_S3_*` connection settings when present. Otherwise it reads the legacy `KONAE_S3_*` settings.
- Supply `KONAE_COPY_SECRET` when the copies are encrypted.
- Without `--copy`, restore takes the newest complete copy.

#### Check a complete installation copy in isolation

Run this on a disposable recovery host with temporary disk space. Mount the directory copy read-only or use separate read-only copy credentials. Leave the live data volume unmounted. Supply the original copy and storage secrets through the operator's secret store. Point the storage endpoint and its credentials at an empty disposable bucket named `konae-restore-drill` on `127.0.0.1`. Leave bootstrap unset.

```sh
konae restore --verify-only --copy "$COPY_ID" --from "$COPY_SOURCE"
```

The command stages the installation, replays the app histories, checks the files and databases, clears staged sessions and applies revocations. It removes the temporary directory and leaves the disposable bucket for the operator to discard. It does not publish replacement heads or mark a live restore as complete. Separately test starting the recovered service and opening a private app.

#### Verify one app while other apps run

Use an isolated recovery host with temporary disk space, read access to a signed split v3 copy and an empty disposable RustFS bucket named `konae-restore-drill` on 127.0.0.1. Set `KONAE_COPY_S3_*` for the copy source, `KONAE_COPY_SECRET` for the copy, the original `KONAE_STORAGE_SECRET` and `KONAE_STORAGE_S3_*` for the disposable bucket. Leave bootstrap unset. Use a private temporary directory and keep the live volume unmounted.

```sh
konae restore --verify-only --app "$APP_ID" --copy "$COPY_ID" --from "$COPY_SOURCE"
```

This checks the signed point, replays the app histories into scratch storage, checks files and sources, invalidates the staged sessions and reconciles the signed revocation record. It does not acquire the live volume or activate the staged app. It prints the two point IDs and elapsed time. Discard the isolated bucket and scratch storage after the drill. Activation requires a new safety copy and fresh checks. Use the live procedure for a data rollback on the same publication, or the offline procedure for a release change.

#### Restore one app from a split v3 copy

For a data rollback on the same release, see [Restore one running app](#restore-one-running-app).
For the offline procedure, stop the Kernel first. Keep the installation storage settings and the signed
copy source configured, with bootstrap unset. The selected installation point
contains the exact app point and released/draft source references. The command
checks that point, takes and verifies a complete safety copy, validates the
staged app and its file blobs, applies the signed revocation record, invalidates
that app's sessions, then replaces only its four durable stores and folder.
The other apps remain in the installation catalog. An interrupted store swap
keeps a durable restore record; start the Kernel again to resume it.

```sh
KONAE_DATA_DIR=/data konae restore \
  --from "s3://${KONAE_COPY_S3_BUCKET}/copies-v3/${REPOSITORY_ID}/" \
  --copy "$INSTALLATION_POINT" --app "$APP_ID"
```

`--copy` names the installation point, not the child app point. Omitting it
selects a just-completed safety copy, so name a point to restore older app data.
The source repository must also be configured as a signed safety-copy target.
Start the Kernel after success; sign in again and check the selected app's rows,
private files, published build and revoked credentials.

From S3 with `KONAE_COPY_SECRET` set, restore takes the newest complete copy whose manifest is encrypted and carries a signature that verifies under the secret. It prints a line for each copy it skips and why. It stops after 50 skipped copies, or at the first copy it cannot read. So with a secret set and no `--copy`, a copy someone else planted in the bucket neither restores nor hides the genuine ones. A manifest over 4 MiB is refused.

#### Restore one running app

On Unix, the running Kernel can replace one app's four databases and folder while other apps serve requests. This discards changes made after the selected point and signs out the selected app's users. Use a signed split v3 target configured on the running Kernel. Keep installation storage enabled and bootstrap unset. Use the offline procedure when the project and app IDs differ, the publication or hostname changed, or the build requires reconstruction.

Set `KONAE_LIVE_RESTORE_DIR` on the service and the local command to the same absolute private directory. Use a separate directory for each installation, owned by its service account with mode 0700, for example `/run/konae-restore`. Only the service account should control that directory or its parents. The Kernel creates a local Unix socket there on startup. Treat access to the socket as permission to replace data. Leave the variable unset to disable the listener. Test the procedure on a disposable installation before enabling it on a live volume.

Run as the service account. Use the installation copy ID from the configured directory or S3 repository.

```sh
konae restore --live --app "$APP_ID" --copy "$INSTALLATION_POINT" --from "$COPY_SOURCE"
```

The Kernel stages and verifies the point, checks the current build, takes a fresh safety copy, then drains the selected app. It compares all four confirmed histories and source versions with the state before the safety copy. A change cancels activation. Arrange a quiet period for that app before retrying. Other apps can keep serving. The selected app may queue requests or time out during the swap.

Live restore refuses a point from when the app was public if the app is private now. An offline restore brings back the visibility and signup of its point, so check both before people return.

Save the returned safety copy ID. Confirm the selected app's page, a new sign-in, a known row and a private file. Check a sibling app with its original session. If the command loses its connection, inspect the Kernel and the app before repeating it. If the Kernel reports that activation paused the app, resolve the storage error and restart the Kernel to resume the durable restore record. An interruption can still require an installation restart.

#### What restore refuses and checks

Restore holds `kernel.lock` until activation finishes. The destination may contain the lock and the filesystem's `lost+found` directory. Any other entry stops restore.

Restore also refuses these:

- a missing manifest
- a wrong or missing encryption key
- a sealed manifest whose signature fails
- with a copy secret set, an explicitly selected S3 copy that is not encrypted and signed

A missing or invalid revocation record leaves the recovered installation in maintenance.

Before it changes account state, restore reads back each staged file and compares its size and SHA-256 with the selected manifest. It checks SQLite integrity and foreign keys, project ownership, app folder IDs, published artifacts, addresses and indexed files. A private upload keeps its original app user. A draft keeps its sources and can have no published artifact.

#### What restore clears

Restore clears owner and app sessions, entry links, account challenges, MCP credentials, OAuth codes, release plans and unfinished transfers. The operator can inspect completed mail and call history.

- Pending mail ends with `error_kind=restored`.
- Pending calls end with `state=failed` and `error=restored-outcome-unknown`, including jobs that had zero attempts at the cut. The receiver might have accepted one after the cut. Check its records before you issue a replacement.
- A continuation that was processing stays interrupted.
- Scheduled run history survives. At its first tick the timer records the current slot and waits for the next occurrence.

During activation the Kernel syncs the staged files and their directories before it moves them into place. A `.restore-*` directory keeps both binaries closed during an interrupted activation. Leave the incomplete tree in place for inspection, and repeat restore into a fresh empty directory.

#### Signatures and the revocation record

The signatures detect forged or altered manifests and revocation entries. A manifest signature covers each S3 object's home copy, path, size and SHA-256. Restore checks the object's sealed bytes against those signed values, even if the home manifest has expired.

Signatures do not detect removal of an object, removal of a signed entry or replay of a complete older signed copy. Keep the copy bucket and its revocation record protected against deletion and rollback.

A copy can be up to an hour old, so each copy target also keeps a revocation record. The Kernel writes every suspension of an app account or an owner, and every revocation of an API key, passkey or invitation, to `revocations/` on each target before the tool answers. Restore applies the available record before installing, so recorded suspensions and revocations survive the restore.

If restore cannot read the record, because the target is unreachable or has no `revocations/started.json`, it still installs. But every app starts in maintenance. Each app shows its maintenance page, and owner changes are refused. Then either apply the record once it is reachable, or reopen without it after you check suspensions and keys by hand.

```sh
KONAE_DATA_DIR=/data konae reconcile --from /mnt/copies
KONAE_DATA_DIR=/data konae reconcile --without-record
```

Stop the Kernel before you run `reconcile`. For a held restore of an encrypted S3 copy, supply the same copy key and the signed S3 record. Start the Kernel after the command finishes.

An app that was in maintenance before the copy stays in maintenance after a restore, because its state travels in the copy.

#### Return to 0.31.0

Version 0.31.0 cannot read a live head that contains WAL pages. Rehearse the rollback on a disposable installation first. Restoring ends active sessions and discards changes after the selected point.

1. Pause writes. Confirm that a complete restore point or independent copy includes the last write to every app.
2. Stop the server. Use the **new Kernel** to verify and restore the whole installation. Follow the steps for [a point](#restore-an-earlier-point) or [verify the copy](#check-a-complete-installation-copy-in-isolation) and [restore it](#restore-an-earlier-s3-copy). Leave out `--app`. Verification alone leaves the live heads unchanged. Wait until the next step before restarting the server.
3. Check standard error before starting 0.31.0. A full restore seals the last WAL segment of deleted projects so the old Kernel can sweep them. If you see `Do not roll back to 0.31.0`, keep the new Kernel even if the command exited successfully. It can recover active apps while a deleted project remains unreadable. Resolve the storage or lease error and repeat the restore while writes remain paused.
4. Once the restore succeeds without that warning, start 0.31.0. Sign in again, check the last confirmed rows and private files, and check the next sweep for errors before resuming writes.

#### Restore an earlier point

This returns an app or the whole installation to a [restore point](#restore-points-in-the-bucket). It writes the earlier state as a new version. Before that it writes a point with the state you leave, which stays in the bucket until it expires.

1. Stop the server. Keep its `KONAE_STORAGE_*` settings with bootstrap unset, and `KONAE_COPY_SECRET` if it is set.
2. List the points. Pass an ID from the list or a UTC time such as `2026-12-24T09:55:44Z` to `--copy`. The command uses the newest point at or before that time.

    ```sh
    konae restore --list
    ```

3. Check the point first. This writes only to a temporary folder. For a single app, add `--app "$APP_ID"` to verify just that app.

    ```sh
    konae restore --verify-only --copy "$POINT"
    ```

4. Run only the command for the scope you verified. The first restores one app. The second restores the whole installation. The command prints the name of the point that keeps the current state. If it cannot write that point, it stops and changes nothing. When the current data is already damaged and you accept losing it, add `--discard-current`.

    ```sh
    konae restore --app "$APP_ID" --copy "$POINT"
    konae restore --copy "$POINT"
    ```

5. Start the server. Sign in again and check the rows and private files you expected.

The restore waits for the leases of the server you stopped, at most `KONAE_STORAGE_LEASE_SECONDS`. Sessions end, and suspensions and revocations made after the point still apply. The app returns with the build it had at that point, without a rebuild, and with the files that somebody deleted after it. In `--app`, the other apps keep their data. If a round could not save an app, the command names the app and the earlier point it comes from.

#### Restore an earlier S3 copy

For an installation with the layout of 0.29, and for copies that an earlier version wrote. This command rewinds the installation's confirmed state, including app data, by writing new versions to the existing S3 heads. Every app in the selected copy must already have its S3 repository. The copy must have a revocation record the Kernel can reconcile.

1. Stop the server. Keep its `KONAE_STORAGE_*` settings with bootstrap unset. If the copy was written with a separate `KONAE_COPY_SECRET`, supply that secret too.
2. Set `COPY_ID` to the intended copy ID and run the installed server binary. Use `kernel` in place of `konae` on a standalone installation.

    ```sh
    konae restore --from "s3://${KONAE_STORAGE_S3_BUCKET}/copies/" --copy "$COPY_ID"
    ```

3. Start the server. If it reports that it finished an interrupted restore, start it again. The restore record lives in S3, so this also works after loss of local staging.
4. Rebuild any pending publications. Sign in again and check the apps, rows and private files you expected at that point. On Konae, check the project list too. An app absent from the restored catalog stays unavailable even if its folder still exists.

### File bytes in a bucket

With installation storage, the default S3 key for a live file is `apps/<app id>/files/<file id>` in the `KONAE_STORAGE_S3_BUCKET` bucket. Layout 1 uses `<app id>/<file id>` unless you assigned a [named key](#put-existing-files-under-named-s3-keys). In local mode, it keeps bytes in each app's `data/files/` unless you set `KONAE_S3_BUCKET` for files alone. The app's `data/files/index.json` records which Files entries exist and who may read them. The browser transfers files through the Kernel. [File store decision](./adr/0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md)

To keep live files on disk and send encrypted copies to S3:

1. **Leave the live bucket unset.** Leave `KONAE_S3_BUCKET` unset.
2. **Set the copy bucket.** Set `KONAE_COPY_S3=1`, `KONAE_COPY_SECRET`, and the copy bucket, endpoint and credentials.

The copy includes the indexed files. The dedicated S3 connection also applies to v3 repositories and revocation records. Installations without dedicated copy settings use their existing `KONAE_S3_*` connection for copies.

If the live store already uses S3, stop the Kernel and run `files-migrate --to local` with the original `KONAE_S3_*` settings. Once migration succeeds, remove those settings and configure the separate copy destination.

`files-store.json` in the data directory records the store identity. A Kernel whose settings name another store refuses to start. With `KONAE_S3_BUCKET`, every upload uses `<app id>/<file id>` at the bucket root. `files-migrate` moves the bytes between the data directory and the bucket the settings name.

If `files-store.json` still records the `files/` prefix, stop the Kernel and run `files-migrate --to s3` with Konae v0.14.4 and the same bucket settings before upgrading. That version copies indexed files to the bucket root and checks them before it updates the marker. If the migration stops partway through, rerun it with v0.14.4. Keep the old objects until migration and read-back succeed.

```sh
KONAE_DATA_DIR=/data konae files-migrate --to s3
KONAE_DATA_DIR=/data konae files-migrate --to local
```

When moving files between disk and S3, `files-migrate` copies every indexed file and reads it back to compare its SHA-256. It records the new store before removing the old copies. A missing file or a mismatch stops it before the marker changes.

An upload writes its bytes before its index entry, and a delete removes the entry first. So a crash can leave bytes that no index names. In layout 2, `files-reconcile` leaves those objects to the [sweep](#restore-points-in-the-bucket) because earlier points may still need them. On disk or in a bucket without restore points, `files-reconcile` removes eligible objects once they are an hour old. Use `--dry-run` to count them first. It scans app folders on the data volume and apps registered in the installation storage catalog. A root key that only looks like an app ID does not authorize deletion. Each S3 upload carries `konae-owner=files-v1` object metadata. Recovery preserves that metadata when it republishes a file. Reconciliation checks the metadata before counting or deleting an orphan. Older objects without it remain in the bucket.

A serving Kernel holds `kernel.lock` in the data directory, so both commands refuse while it runs. A Kernel started while `files-migrate` runs refuses to start.

A copy carries each indexed file's bytes from its live store after the app's locks are released. So a restore needs only the copy destination, and it lands the bytes in each folder. If the installation used live S3 files, run `files-migrate --to s3` after restore to move them back to that live bucket. With live files on disk, the restored folders already contain the live bytes.

#### Put existing files under named S3 keys

With one folder per app, the key of an upload is always `apps/<app>/files/<file id>`, and `files-place` refuses. This section applies to the layout of 0.29.

An operator can recover an application's previous key layout after a migration. The browser continues to use the file ID. The Files index keeps the uploader, access rules and display name. An unmapped file, including a new upload, keeps its ID key.

1. Prepare a private layout document. Give the app ID, file ID, logical folder and the desired S3 leaf name for each file. Recover the assignment from the application's records. Leave files whose assignment is unknown out of the document. Two entries in an app must have different destination keys.

   ```json
   {"version":1,"deployments":{"app_archive":[
     {"id":"90778690-dd30-486d-88ca-98af740151c6","folder":"collection/42","name":"report.pdf"}
   ]}}
   ```

2. Compute the SHA-256 of the document's exact bytes. Put those bytes at `.konae/files/layouts/<sha256>.json` in the same private bucket as the files. Set `KONAE_S3_FILE_LAYOUT` to that digest for the following operator commands. The inventory can contain private filenames and belongs under the bucket's access controls. When extending an existing layout, include its assignments.
3. Run `konae files-place stage app_archive` with the installation's data directory and S3 configuration. The command creates `collection/42/report.pdf` in the app's folder if the key is free. It compares the bytes at both keys by SHA-256 and checks their size against the Files index. An occupied key belonging to another file stops the operation. Staging can run while the app serves traffic.
4. Stop the serving process. Run `konae files-place apply app_archive` with the same environment. It recovers the installation, verifies the files again and publishes their logical folders. It then conditionally updates the active S3 layout and reads it back. Restart the service. Readers, range requests, writes, exports and installation copies now resolve the same file IDs to the named keys. Both commands also work with the standalone `kernel` binary.
5. Check the folders through Files, open a private file with an authorized app account and confirm that signed-out access is refused. Compare the reported inventory SHA-256 against a copy or export. Hash one line per mapped file in file-ID order, with the ID, decimal byte count and lowercase content SHA-256 separated by tabs, followed by a newline. Run `konae files-place retire app_archive` with the same digest to remove the flat duplicates. This checks both contents, removes each original by its observed ETag and reads back its absence. Staging and activation retain the original objects. Downgrading an installation with an active layout requires restoring current bytes at their ID keys before starting an older binary.

The bucket holds the active digest at `.konae/files/active-layout`. A fresh installation recovering the same bucket reads that digest. An exported app carries its folders and file bytes. A different bucket uses its own physical layout.

## Verified accounts

Owner accounts and app accounts share one account core in the Kernel. An account is pending, active or suspended, and only an active account gets a session. Every session check reads the state, so suspension ends the sessions an account already holds.

`KONAE_ACCOUNT_VERIFICATION` chooses the mode for the whole installation:

- `local`, the default, creates an active, unverified account at signup and signs it in. Local development works without email.
- `required` creates a pending account with no password at signup and sends a verification link. The person opens the link, chooses the password and becomes active. Recovery sends a 30-minute link that sets a new password and ends every earlier session.

Switching an installation to `required` moves every account that never verified, owners and app users alike, to pending, and revokes its sessions. IDs, rows and file owners stay. Those people enter again through **Forgot your password?**, which sends them a verification link.

The Kernel makes the switch the first time it opens each identity database in the new mode, so no account whose email nobody proved stays active. Switching back to `local`, and later to `required` again, moves the accounts created unverified in between.

`required` needs a mail transport. Without one, signup and recovery answer 503 with an explanation, and active accounts still sign in. `KONAE_MAIL_TRANSPORT=development` writes each link to `mailbox.jsonl` in the data directory with `0600` permissions. That file holds live links, so use it only on a machine you control.

## Account email

Signup, recovery and invitation links, and notices, leave through the mail queue in `konae.sqlite` in the data directory. The Kernel stores the job in the same transaction as the link's challenge, so a request stores both or neither. A worker inside the Kernel sends due jobs every few seconds and whenever a job arrives. A request never waits for the provider.

Choose a transport with `KONAE_MAIL_TRANSPORT`:

- `resend` sends through Resend's HTTP API. Set `KONAE_RESEND_API_KEY` and a `KONAE_MAIL_FROM` on a domain verified in Resend. Each request carries the job ID as its `Idempotency-Key`, so a retry after a restart is the same email to Resend.
- `smtp` sends through any SMTP server with STARTTLS, the default, or implicit TLS. Set `KONAE_SMTP_HOST`, the credentials and `KONAE_MAIL_FROM`. SMTP has no idempotency key. A Kernel stopped between the server's answer and the queue's record sends that one email twice.
- `development` writes to `mailbox.jsonl`, as above, and sends nothing. `/_konae/health` and `mail_status` then answer `delivery: "local-mailbox"` with a warning that no email leaves the server, and `mail_status` names the file. A Kernel whose public origin or MCP origin is `https://` still starts with this transport, and prints a warning at startup that names the mailbox file.

With `development`, an app invitation answers `delivery: "local-mailbox"` with its `acceptUrl`, which works once, so the owner can send the link by hand. A retry with the same idempotency key answers `queued` without the link.

### Sender preflight

Before it sends anything, the Kernel runs the sender preflight.

- For Resend, the sender's domain must be `verified` in the account. A key with `sending_access` cannot read domains, so set `KONAE_RESEND_DOMAINS_KEY` to a full-access key or the preflight refuses.
- For SMTP, the preflight connects, negotiates TLS and authenticates. Whether the server lets that account send as the sender address is the provider's rule. A refusal there shows as failed jobs.

While the preflight refuses, signup and recovery answer 503 and nothing is queued. A refused preflight runs again every 10 minutes. On Konae, the owner tool `mail_status` with `refresh: true` runs it at once. `/_konae/health` reports the transport, whether it is sending, the queue depth and the kind of the last failure.

### Job states and keys

A job is `pending` until the provider takes it. Then it is `accepted`, and `delivered` when the provider reports delivery to the recipient's server, or `failed`.

- A provider outage keeps jobs pending, with up to nine attempts. The first wait is 30 seconds, and each wait doubles up to an hour.
- A job whose link was replaced, used or expired before sending fails without being sent.
- Delivery says the recipient's server took the email, not that a person read it. It never activates an account.

The Kernel encrypts each queued link with AES-256-GCM under a key derived from `KONAE_MAIL_SECRET`. When that is unset, the key comes from `KONAE_SETUP_KEY` on `konae` and from `mail-key` on `kernel`. The Kernel deletes the link once the provider accepts the email.

When both binaries enqueue mail on the same volume, give both processes the same `KONAE_MAIL_SECRET`. Changing the secret leaves pending links unreadable, so those jobs fail and people ask for a new link.

To record delivery, add a webhook in Resend that posts `email.sent`, `email.delivered`, `email.bounced`, `email.failed` and `email.suppressed` to `<KONAE_PUBLIC_ORIGIN>/_konae/mail/resend-events`. Set `KONAE_RESEND_WEBHOOK_SECRET` to its signing secret. The Kernel rejects an event without a valid signature, records each event ID once, and only moves a job forward.

### Mail limits

The limits refuse a request with 429 and queue nothing. Account email has these limits:

- 3 a minute and 10 a day for each address
- 20 requests an hour from one client address
- 100 a day for the apps of one owner
- 100 a day for one app
- 1,000 a day for the installation

Notices from a mutation's `notify` count apart, with 200 a day per app, 500 per owner and 50 per address from one app. So a busy app never uses up the account email that signup and recovery need. Every email counts toward the installation's 1,000.

The address and client limits count requests, including those for addresses with no account, so a refusal never tells who has one. The `KONAE_MAIL_LIMIT_*` variables change the limits.

The mail tables travel in copies of `konae.sqlite` with their links still encrypted. A restore ends every pending job, because the restore invalidates the challenges their links carry. An export does not carry the queue.

### The first email

To send the first real email through Resend, do these in order:

1. **Verify the sender's domain.** Verify it in Resend, and set `KONAE_MAIL_FROM` to an address on it.
2. **Set the transport.** Set `KONAE_MAIL_TRANSPORT=resend` and `KONAE_RESEND_API_KEY`. When that key has `sending_access` only, also set `KONAE_RESEND_DOMAINS_KEY` to a key that can list domains.
3. **Set the mail secret.** On `konae`, set `KONAE_MAIL_SECRET` to 32 or more characters, and keep it. A new value leaves pending links unreadable.
4. **Require verification.** Set `KONAE_ACCOUNT_VERIFICATION=required`.
5. **Add the webhook.** In Resend, add a webhook to `<KONAE_PUBLIC_ORIGIN>/_konae/mail/resend-events` and set `KONAE_RESEND_WEBHOOK_SECRET` to its signing secret, so jobs move past `accepted`.
6. **Start the Kernel.** While the sender preflight fails, signup and recovery answer 503.
7. **Check the sender.** Call `mail_status` with `refresh: true`, for example `bun run konae -- tool mail_status '{"refresh":true}' --dir ./my-app`. `sending: true` means the preflight passed.

### Suspending an owner

The operator suspends or resumes an owner account from the server.

```sh
konae owner-account-suspend owner@example.com
konae owner-account-resume owner@example.com
```

Suspension ends the owner's sessions, open links, agent credentials and OAuth codes. Projects and app accounts stay. A resumed account is active if it ever verified, and pending otherwise. [Verified accounts in the reference](./reference/accounts.md#verified-accounts) lists the routes and tools.

## Owner admission

This section applies to `konae`. A new owner account needs an invitation code the operator issues on the server. The setup key creates only the first owner.

Run these with the same `KONAE_DATA_DIR` as Konae. They work while it runs. [Add a second owner](./guides/add-a-second-owner.md) walks through them under `bun run dev:local` and Compose.

```sh
konae owner-code-create --expires-in 14d --note "For Ada"
konae owner-code-list
konae owner-code-revoke code_1a2b3c4d5e6f
```

`owner-code-create` prints the code once, with its ID and expiry. Konae stores only a SHA-256 hash of it in `konae.sqlite`.

- A code has 25 characters from Crockford's base32 alphabet, about 125 random bits. Case, dashes and spaces do not matter.
- A code expires after 14 days by default. `--expires-in` takes hours or days from `1h` to `90d`.
- `owner-code-list` shows every code with its state (open, used, revoked or expired), its note, and the owner it produced with that account's state.
- `owner-code-revoke` stops an open code. A used code cannot be revoked, so suspend its owner instead.

The person enters the code on either sign-in page under **Create owner account**. One transaction consumes the code and creates the account, so two people racing with one code produce one account. Under `KONAE_ACCOUNT_VERIFICATION=required` that account is pending until its email is verified, as in [Verified accounts](#verified-accounts). In `local` mode it is active at once.

A code presented for an email whose account is active or suspended is consumed and creates nothing. The answer is the same as for a new email, so a code holder cannot test which owners exist. A signup that started from an MCP client's OAuth consent carries the consent path in the verification link, and returns there after the password is set.

### Sign-in and tokens

Owners sign in at `/_konae/owner/login`. The editor opens that page directly. `/platform-access` serves Clerk sign-in only, and Clerk OAuth returns there.

Browser sign-in establishes the owner's session. From that session, the owner can create a delegated token for 1, 7 or 30 days. Clerk caps it at one hour. CLI `konae login` creates its own delegated token, usually for 24 hours, and for one hour when the installation uses Clerk.

### Owner passkeys and installation counts

On a native Konae installation, open **Owner account** at `/_konae/owner/login`. Choose **Add passkey**, name the key and confirm your password. Follow the device prompt. Sign out and choose **Sign in with a passkey** to test it. Keep your password for recovery. Clerk installations keep their existing sign-in flow.

Use the editor's configured HTTPS hostname or `http://localhost` with the configured port for development. The browser must support WebAuthn JSON conversion. With `bun run dev:local`, set `KONAE_DEV_AUTO_LOGIN=0` to test manual sign-in at the editor URL. On a new hostname, sign in with your password and register a new passkey.

The **Installation** panel shows four totals. It counts native owner accounts in all states, projects including drafts, published apps including sleeping apps, and their main databases. It excludes account, Usage and secret stores from the database count. The panel reveals no names, addresses, project details or app data.

The operator grants access to a specific passkey. Konae keeps existing grants during an upgrade. Registering a key gives no new access to installation counts, even for the first owner. To see the totals, choose **Owner account > Installation > View counts** and confirm with an approved key. The page clears the totals after ten minutes.

To approve a key, ask the owner to confirm the reference shown under the chosen passkey. Stop Konae and run the server binary with the same installation settings and `KONAE_DATA_DIR`. Replace the sample email and reference with that owner's values.

```sh
konae owner-dashboard-grant owner@example.com 12345678-1234-4123-8123-123456789abc
```

Restart Konae after granting access. To revoke access, stop Konae, run the following command and restart it.

```sh
konae owner-dashboard-revoke owner@example.com 12345678-1234-4123-8123-123456789abc
```

Removing a key signs out the owner's other browser sessions and removes that key's grant. Suspension clears all dashboard grants for the owner. Resetting the password removes that owner's passkeys. A full installation restore clears all owner passkeys and grants so a lost key cannot regain access through an older copy. Register replacement keys and grant access again. Moving or restoring one app leaves owner access alone.

### The setup key

The setup key creates an account only while the owner tables in `konae.sqlite` hold no account and no code has ever been issued. A first owner whose verification link was lost can sign up again with the key for a new link, or use **Forgot your password?**.

Once a second account exists or the first code is issued, the key creates no account. Revoking every code does not bring it back, so a leaked key does not open owner signup. The owner sign-in page asks for the key only while it can still create an account, and asks for a code otherwise.

Local development keeps one allowance. With the default `local-development-key`, which Konae accepts only on loopback unless `KONAE_ALLOW_DEFAULT_KEY=1`, the key keeps creating owners until the first code is issued.

## Rate limits and trusted proxies

| Who | Limit |
| --- | --- |
| Signed-out visitors calling anonymous actions | 30 calls per 10 seconds per client address and Deployment. Further calls return `rate-limited` until the bucket refills |
| Each signed-in app user | 120 action calls per 10 seconds |
| App login and signup | 10 attempts per minute per client address, and 5 per minute for one email address from one client address, counted separately for each Deployment |

IPv6 clients share one bucket per /64. Further login and signup attempts get HTTP 429 with `Retry-After`.

After 100 wrong passwords for one email in an hour, logins for that email wait, correct ones included. Each client address adds at most 20 failures per hour to that count, so it takes at least five addresses to pause an account. Owner login and signup have the same limits.

The Kernel counts the socket peer address. It reads `X-Forwarded-For` only when the peer is listed in `KONAE_TRUSTED_PROXIES`. Then it takes the rightmost entry that is not itself a listed proxy.

A trusted proxy must append the address it received the request from to `X-Forwarded-For`. It must never pass the client's header through unchanged, or clients choose their own bucket. The bundled Nginx configuration appends it with `$proxy_add_x_forwarded_for`. List the Nginx address in `KONAE_TRUSTED_PROXIES` to count visitors separately behind it.

Each app database is capped at 256 MiB and each identity database at 64 MiB. Writes past that fail with "database or disk is full".

## Configure Documents, OCR, FTPS and App MCP

- [Documents](./documents.md#renderer-setup-and-limits) uses the Typst version bundled in the images. Native Kernels can set `KONAE_DOCUMENTS_TYPST_BIN` to the executable path.
- [OCR](./guides/extract-text-from-files.md) uses Poppler and Tesseract. The default images and the OCR sidecar include English and Spanish language data. For native installations, set `KONAE_OCR_PDFINFO_BIN`, `KONAE_OCR_PDFTOTEXT_BIN`, `KONAE_OCR_PDFTOPPM_BIN` or `KONAE_OCR_TESSERACT_BIN` to override the corresponding executable. `KONAE_OCR_LANGUAGES` defaults to `eng`. Combine installed languages with `+`, such as `spa+eng`.

### Let a trusted app process work after sign-out

The Kernel can run a specific authenticated Function on behalf of an active app account after its session ends. This gives future releases of that app the same authority. Inspect its code and account filters before granting access. Use a dedicated account when possible. The Kernel checks that queries bind the actor ID. The app must use that binding to restrict the rows it returns.

Set `KONAE_PROCESSING_TIMEOUT_MS=30000` and mount a read-only JSON file at the absolute path in `KONAE_BACKGROUND_FILE`. Replace the example IDs with the deployment ID and the app account ID. Restart the Kernel to load or revoke grants. A transfer carries the app's tables and Functions. The operator at the destination must grant access separately.

```json
[
  {
    "app": "app_example",
    "user": "account_example",
    "function": "archive",
    "ready": "jobs.ready",
    "pending": "jobs.outstanding",
    "timeoutMs": 20000
  }
]
```

The Kernel accepts up to 64 grants in 64 KiB, one per account in each app. Grants for the same app must specify the same timeout. The worker visits those accounts in turn, with one active job per app and two across the installation. It waits three seconds after an idle pass. Each check can reopen a sleeping S3 app and reset its idle timer, even if the account has no work. Leave `KONAE_BACKGROUND_FILE` unset to avoid these checks. Kernel test mode skips the worker. See [ADR-0029](./adr/0029-background-work-for-an-app-account.md).

The app must enable auth, actions and functions. Both selectors are authenticated queries with an actor ID binding, no inputs, no pagination and at most one row. The ready row must fit in 2 MiB of JSON.

The worker posts that row to the named authenticated Function using `?op=background&phase=claim&key=UUID`. A 204 ends the step. A 200 starts the run phase with the same key and body. A non-success response from run triggers the fail phase. Each phase has a separate idempotency key and deadline. Check the actor, job version, lease and page in the app's mutations. HTTP clients can also call this route. Use an expiring lease so another worker can recover after a restart.

Before publishing, drain retained Files deliveries and pause or finish work for each granted account. A row from the pending query blocks publication, even while the worker is between steps. Keep both selectors and the authenticated POST Function in the next release. When upgrading an app without these selectors, check its existing backlog before enabling grants. Resume paused work only with a compatible processor and base revision.

### Deploy OCR as a sidecar

The Kernel uses the local OCR executables by default. To run OCR in a separate container, apply `docker-compose.ocr.yml` to the local Compose stack and enable the `ocr` profile.

```sh
scripts/dev-compose.sh -f docker-compose.yml -f docker-compose.ocr.yml --profile ocr up -d --build
```

The override builds Konae with `KONAE_INCLUDE_LOCAL_OCR=0`, which leaves the OCR packages in the sidecar image. For another deployment, build `Dockerfile.ocr`, mount a dedicated socket directory, and set `KONAE_OCR_SOCKET` in the Kernel to the absolute path of the mounted socket. The sidecar creates `/run/konae-ocr/ocr.sock` with mode `0660`. The two Compose services share group 10001. For native installations, give only the Kernel and the OCR service access to the socket directory and use a shared group. The Kernel mounts the socket directory read-only. The sidecar needs its own writable temporary directory and runs without a network or an app-data mount.

The sidecar includes the same English and Spanish models and uses the language chosen by the Kernel. Upgrade the sidecar before the Kernel. Both overloads share one grant, so the Kernel checks for `ocr.scan/1`, `ocr.pages/1` and the models selected by `KONAE_OCR_LANGUAGES` when publishing or importing a Function that grants `ocr.scan`. A running deployment can reconnect when the sidecar restarts. `KONAE_OCR_SOCKET` selects the sidecar for all OCR calls on the installation, including Intake. Both OCR adapters cap each scan at two minutes and respect a shorter Function deadline. To return to local OCR in Compose, rebuild without the OCR override and recreate the Kernel.

- Email intake maps [IMAP mailboxes](./file-intake.md#receive-email-attachments), [SMTP addresses](./file-intake.md#receive-email-over-smtp) and [authenticated webhooks](./file-intake.md#receive-email-through-a-webhook) to published File intake sources. Keep the bindings and credentials in the installation's private `email-intake.json`.
- [FTP / FTPS](./ftps.md) reads listener and TLS settings from `$KONAE_DATA_DIR/ftp.json`. The operator exposes the control port and the full passive range. Publish the app to apply destinations in `app/ftp.json`. Credential changes take effect on the running listener. Enable `allowPlainFtp` only for destinations that declare `transport: "plain-allowed"`. Omit both TLS files for an FTP-only listener, or configure both for FTPS. Existing credentials bound to File intake still require TLS.
- [App MCP](./mcp-app-tools.md#connect-an-external-client) reads public client registrations from `mcp-app-clients.json` in `KONAE_DATA_DIR`. Each app user signs in and grants specific Action tools.

## Function workers

### TypeScript function workers

The repository integration tests use `KONAE_TEST_FUNCTION_WORKER` to name the runner executable they exercise.

The product images package both runners and the matching Wasm preparer. StarlingMonkey is the default. Set `KONAE_FUNCTIONS_RUNNER_KIND=deno` to select deno_core. If the installation sets `KONAE_FUNCTIONS_RUNNER` explicitly, update that path when you switch engines.

`scripts/build-functions-runner.sh <amd64|arm64> <output-directory>` builds all three executables. Image builds check each SHA-256 before they install them. The release workflow stores them in one architecture-specific artifact, then uses that artifact to build both images.

The Kernel and runner speak `konae-functions-ipc/8`. The Kernel and preparer use the `konae-functions-wasm/1` preparation ABI. Keep all three binaries from the same image build. The runner handshake rejects an engine or protocol mismatch before Invoke. The Kernel latches a mismatch as `worker_protocol_mismatch`. Restart the service after upgrading, to retire hot workers and load the matching binaries.

The images set the preparer path and put the Wasm cache at `$KONAE_DATA_DIR/.konae/wasm-cache`. The entrypoint creates the cache before it drops to the Kernel UID. The cache holds validated native components outside the portable app files.

#### Prepare Functions before an upgrade

A release that changes the Wasmtime version, the engine or the preparer cannot use the native components already in the cache. With local storage, the first start prepares every published Function before the Kernel listens. With synchronous S3 storage, each app prepares its Functions when it first opens, so its first visitor waits. To avoid either wait, run `prepare-functions` from the new image while the current Kernel keeps serving:

```sh
docker run --rm --network=none --security-opt=no-new-privileges:true \
  -v /path/to/data:/data <new-image> prepare-functions
```

For the standalone Kernel image, mount the data at `/kernel`. If the service sets `KONAE_FUNCTIONS_RUNNER_KIND`, `KONAE_FUNCTIONS_WASM_CACHE` or `KONAE_FUNCTIONS_WASM_CACHE_BYTES`, pass the same values and mount the same cache. The command reads the published Functions on disk and writes only to the cache. It keeps the components of the current version, within the cache limit.

If the new version refuses a Function, the command names the app and exits with an error. That app's Functions would return 503 after the upgrade. A dormant app whose files are only in S3 is prepared when it opens.

#### Set up Functions by hand

On a manual installation:

- Set `KONAE_FUNCTIONS_PREPARER` to the matching binary.
- Set `KONAE_FUNCTIONS_WASM_CACHE` to an existing directory with mode `0700`, owned by the Kernel user.
- Keep that directory off a `noexec` file system, because workers map native code from it. On Linux the Kernel refuses such a cache.

Function-free installations can start without a runner, preparer or cache.

Startup checks each published function app. An installed app that fails preparation keeps its pages and other routes. Its functions return 503, and the Kernel logs the preparation refusal. If a native cache entry goes missing after startup, the first cold request returns 503 and queues repair. Retry after the cache is ready.

The Wasm worker uses Docker's default seccomp and AppArmor profiles.

- The Kernel keeps `CAP_SETUID`, `CAP_SETGID` and `CAP_KILL`. The worker clears supplementary groups and capabilities, sets `no_new_privs`, and receives finite rlimits.
- The 40 GiB address-space limit covers eight 4 GiB Wasmtime pool reservations, one for each Function a worker keeps loaded, their 32 MiB guard regions and process headroom. It does not reserve physical memory.
- A worker keeps up to eight Functions loaded. On Linux it unloads the least recently used one when its resident memory leaves no room for the next. On macOS it uses the size of the component files.
- On Linux with `PAGEMAP_SCAN`, each loaded Function keeps its own memory slot. Wasmtime resets the pages a request wrote before the next request uses the slot.
- Wasmtime enforces linear memory and epoch interruption.
- The Kernel polls worker RSS, and refuses the worker if it cannot read a live worker's RSS.
- Deadline handling kills and reaps the process group before it reuses its slot.
- Wasm does not require cgroup delegation or a private cgroup namespace.

The deno_core path keeps its strict Linux cgroup, Landlock and seccomp policy. It requires cgroup v2 with `memory` and `pids`, a separate worker UID/GID, and the Kernel capabilities needed to create, kill and reap workers. Set `KONAE_FUNCTIONS_CGROUP` to the operator-delegated subtree. Do not share it with another service.

### Strict Linux deployment check

The deno_core strict deployment check requires Linux x86-64 or ARM64, cgroup v2, Landlock ABI 2 or later, and seccomp. Its service manager must provide an isolated writable subtree, private cgroup and PID namespaces, and the required Kernel capabilities.

Wasm uses the default container security profiles and does not require delegated cgroups. Both policies require the architecture-matched packaged runner and a separate non-root worker UID/GID. Do not set `KONAE_FUNCTIONS_DEVELOPMENT=1` in production.

Before serving traffic, run an exported app through the final image with an empty Wasm cache. Record these:

- health, authenticated GET and POST results, and SQLite read-back
- worker PID and UID/GID, `CapEff`, `NoNewPrivs` and `Seccomp`
- host kernel, image digest and Docker security options

Exercise deadline and RSS kills, and confirm the worker exits before its slot is reused. Cold start after preparation must stay below 250 ms. Paired warm GET, POST and the slowest repeated Hono case must stay at or below 1.5 times the deno_core snapshot result.

On Ubuntu 24.04 amd64 and arm64, the Kernel image job runs the Wasm export under Docker defaults. The same job checks the packaged deno_core runner with development polling. The `strict-linux` job checks deno_core with delegated cgroups, Landlock and seccomp.

The Wasm worker policy differs from the deno_core containment contract. `konae dev` remains a local development path and does not prove Linux worker isolation.

Set `KONAE_FUNCTIONS_DEVELOPMENT=1` only for local development. That mode uses RSS polling and does not apply Linux identity, Landlock or seccomp isolation. macOS development also lacks equivalent OS isolation. Neither mode is a production boundary.

## Security status

- The Kernel binds each runtime request to the Deployment its hostname resolves to. The browser cannot select another database.
- A Private Deployment requires an app session before it serves the shell. The Signup Policy decides who can create that account. A release, an import or a restored backup never opens a Private Deployment. An offline restore is the exception and brings back [the visibility of its point](#restore-one-running-app).
- Set the `files` module option `fileAccess` to `"app-users"` with `module_set` to let signed-in users read all uploads, including existing files. The Kernel checks the session on each file read and keeps deletion with the uploader.
- By default a file is private to its uploader unless it is made public. Only the uploader changes its visibility or deletes it. Uploads need an app session. A signed-out visitor of a Public Deployment may read public files, and an API key reads only the visibilities it names.
- Public HTML is readable by anyone. Data is reachable only through declared actions, and a signed-out visitor reaches only the actions declared `anonymous`. An HTTP route answers only the callers it takes. An action whose route does not answer anyone is not callable through the runtime endpoint.
- The Kernel stores API keys as hashes. A key names the actions and file visibilities it may use, and the runtime endpoint refuses it. Route signatures cover the method, path, query string, body, time and a nonce, and the Kernel refuses a replay across restarts.
- Sessions are opaque, and only token hashes are stored. Cookies are `HttpOnly` and host-only. Under HTTPS the owner and app cookies carry the `__Host-` prefix, so a cookie an app sets with `Domain=<suffix>` never authenticates the editor or another app.
- Every app response carries a Content Security Policy. [Content Security Policy](#content-security-policy) below gives the rules.
- Pending and suspended accounts get no session. Verification and recovery links are single use, expire, answer only their own purpose and scope, and are stored as hashes. Opening a link changes nothing until the person posts the form.
- Every Deployment has its own SQLite files. The Kernel writes mutations in transactions. It keeps a backup in `.konae/backups` on request, before an import and before it restores an earlier backup.
- Action inputs are typed, parameterized and limited in size, and runtime actions cannot run `CREATE`, `ALTER` or `DROP`.
- Owners use first-party sessions and delegated credentials. `KONAE_SETUP_KEY` creates the first owner and never enters the editor bundle, and later owners need an operator-issued invitation code. The Kernel binds to `127.0.0.1` by default. A reachable installation needs its public origin, TLS and, on `konae`, a setup key of its own.
- Both Docker images run the Kernel as an unprivileged user.

### Content Security Policy

Every app response carries a Content Security Policy. Scripts run only from the app's origin, or as the exact inline scripts of each HTML page, matched by SHA-256 hash. So inline event handler attributes and foreign scripts do not run.

`script-src` names neither `'wasm-unsafe-eval'` nor `'unsafe-eval'`, so WebAssembly, `eval` and `new Function` do not run either. The browser reports `Compiling or instantiating WebAssembly module violates the following Content Security policy directive`.

Requests reach only the app's own origin and the origins its `connects` lists. No host can be framed by another origin, and every host sends HSTS when the public origin is HTTPS. The owner's MCP and owner sign-in refuse a request whose `Origin` is an app host before they read any credential. [Isolation of hosted code](./architecture.md#isolation-of-hosted-code) lists the policy.

## The kernel binary on its own

With local storage, `kernel` serves every eligible folder under `<KONAE_DATA_DIR>/apps/<id>/`. At startup it checks each folder as Konae checks a release: `konae.json`, `app/` and `dist/`. It applies the schema change that `app/schema.sql` asks of `data/database.sqlite`, writes the folder's `.konae/`, and prints `Serving <name> at <url>`.

- A folder that fails a check is not served. The Kernel prints why as `Not serving apps/<id>: ...` and serves the others.
- A schema change that loses data needs `KONAE_CONFIRM_SCHEMA` set to the confirmation it prints.
- A folder that has no `.konae/` record yet answers at `<slug>.<KONAE_HOST_SUFFIX>`, or at `<slug>-<six characters>.<KONAE_HOST_SUFFIX>` when another app holds that address.

While it serves, the Kernel reads an app's `konae.json` again within two seconds of a change to the file.

### App commands

`kernel` also runs commands on one app instead of serving: `users`, `invite`, `suspend`, `resume`, `signup-policy`, `api-key`, `secret`, `sql`, `events`, `maintenance`, `enter` and `import`. Each calls the function that Konae's owner tool calls, refuses with the same words and prints its answer as JSON. Add `--app <id>` when the data directory holds more than one app. `kernel help` lists them with their options, and so does an exported folder's `AGENTS.md`.

Stop the serving Kernel before running these commands. They take the same exclusive lock on the data directory as the server. `import` replaces the app's data with the `data/` of an exported folder, after a backup.

Both binaries also run the installation commands `restore`, `reconcile`, `files-migrate`, `files-reconcile` and [`storage-migrate`](./disk-async.md). [`prepare-functions`](#prepare-functions-before-an-upgrade) can run while the Kernel is serving.

### Images

`Dockerfile.kernel` builds an image that holds only `kernel`, with `KONAE_DATA_DIR=/kernel`. An exported folder's `compose.yaml` mounts the folder at `/kernel/apps/<id>` and runs the image that `KONAE_KERNEL_IMAGE` names in the folder's `.env`. The image runs the Kernel and each command as the owner of the app folder, so the files it writes there stay that person's. Under Compose, run `docker compose stop kernel`, `docker compose run --rm --no-deps kernel <command>`, then `docker compose start kernel`.

Each release publishes it as `ghcr.io/danibram/konae-kernel:<version>`, and Konae itself as `ghcr.io/danibram/konae:<version>`. The `konae` image also holds the built editor and serves it on the editor host. So one container answers the editor, the owner's MCP and the apps. [Releasing](./releasing.md) covers the tag and the changelog.

To build locally, run `scripts/build-functions-runner.sh <amd64|arm64> .konae/functions-runner` and `scripts/build-functions-images.sh .konae/functions-runner <tag-prefix>`. The Dockerfiles verify the Wasm runner, deno_core runner and preparer against their SHA-256 values.

### konae dev

`konae dev` runs `kernel` on one app folder for its author. It builds the binary unless `KONAE_KERNEL_BIN` names one.

- It binds `127.0.0.1` on port `8796`. It keeps its data directory at `<folder>/.konae/kernel`, where `apps/<id>` links back to the folder, and uses the folder's own `data/`.
- Test mode writes email to `<folder>/.konae/kernel/mail-testbox.jsonl`, captures outbound calls, pauses schedule timers, refuses Google sign-in and blocks browser connections to other origins.
- npm scripts and shell commands run as the current OS user.
- It sets local signing secrets for `actions.json`, prints a `kernel invite` command for a test account, and serves the event and control page on port `8797`.

It drops every `VITE_` variable, and every other `KONAE_` variable except these:

- `KONAE_SCHEDULE_MIN_SECONDS`
- `KONAE_FUNCTIONS_RUNNER`, `KONAE_FUNCTIONS_RUNNER_KIND`, `KONAE_FUNCTIONS_DEVELOPMENT`, `KONAE_FUNCTIONS_CGROUP`, `KONAE_FUNCTIONS_UID`, `KONAE_FUNCTIONS_GID`, `KONAE_FUNCTIONS_PREPARER`, `KONAE_FUNCTIONS_WASM_CACHE` and `KONAE_FUNCTIONS_WASM_CACHE_BYTES`
- `KONAE_OTLP_TRACES_ENDPOINT`, `KONAE_OTLP_TRACES_HEADERS` and `KONAE_OTLP_TRACES_SAMPLE_RATE`

Wasm development needs the runner, the Rust preparer, and a private cache directory that stays out of app exports.

`dev --reset` takes a lifecycle lock, backs up data and local queues, imports the latest pulled snapshot or empties local data, then retires unfinished effects. It prints reset IDs, the backup path and retirement counts, and restores the backup if reset fails. Stop the server before you reset.

## The local stack

`bun run dev:local` starts Konae on port `8790` and the editor on port `4173`, without Docker, with its data in `data/kernel-local`. It sets `KONAE_MAIL_TRANSPORT=development`, so account and invitation email lands in `data/kernel-local/mailbox.jsonl`. The [README](../README.md#run-it-locally) has the first steps.

| Mode | Process | Listens on |
| --- | --- | --- |
| `bun run dev:local` | Konae | `127.0.0.1:8790` |
| `bun run dev:local`, `bun run dev` | The editor, Vite | `127.0.0.1:4173` |
| `bun run kernel` | Konae | `127.0.0.1:8787` |
| Compose | The gateway, the only published address of the editor and the apps | `127.0.0.1:8080` |
| Compose | The S3 store, RustFS | `127.0.0.1:9000` |
| Compose | `kernel` and `builder`, inside the Compose network only | `8787` and `4173` |
| `konae dev` | The Kernel | `127.0.0.1:8796` |
| `konae dev` | The events page | `127.0.0.1:8797` |
| An exported folder's `compose.yaml` | The Kernel | `127.0.0.1:8787`, or `KONAE_PORT` |
| `bun run test:e2e:local` | The editor, then Konae | `127.0.0.1:4176`, then `127.0.0.1:8794` |

`bun run dev` alone starts only the editor. It proxies `/mcp` to `http://127.0.0.1:8787` unless `KONAE_KERNEL_URL` says otherwise. `konae dev` takes `--port` and `--events-port`. The end-to-end suite reads `KONAE_EDITOR_URL` and `KONAE_TEST_KERNEL_PORT`.

The complete stack, with an Nginx gateway and an S3 store, runs under Compose.

```bash
scripts/dev-compose.sh up --build
```

Open [http://app.localhost:8080](http://app.localhost:8080). The gateway sends `/mcp`, `/_konae`, `/oauth` and `/.well-known` on that host to Konae. It sends every other path to the Vite editor in the `builder` service, so an editor change under `src/` shows without a rebuild.

Published apps get addresses such as `http://tiny-tasks.localhost:8080`, or `http://tiny-tasks-a1b2c3.localhost:8080` when that slug is already taken. `*.localhost` resolves to this machine in current browsers without editing `/etc/hosts`.

Compose publishes the gateway and the S3 API on `127.0.0.1` only. The Konae container binds `0.0.0.0` inside the Compose network with the development setup key, so the Compose file sets `KONAE_ALLOW_DEFAULT_KEY=1`. Do not copy that setting to a reachable installation.

The `rustfs` service keeps the existing `minio-data` volume so the file index still points to the same objects. Its API answers at [http://localhost:9000](http://localhost:9000) with the development credentials `konae` and `konae-secret`. Compose creates one private `konae` bucket and names it in `KONAE_S3_BUCKET`, so file bytes go under `<app id>/<file id>` at the bucket root. Set `KONAE_COPY_S3=1` to send copies under `copies/` as well. The bucket must exist before the Kernel starts. `docker compose down -v` starts the stack with empty volumes.

Without `KONAE_STORAGE_*`, the Kernel's volume stays the authority. Every app folder lives there, and mutations run against the live database. A Kernel started on an empty volume serves nothing until `restore` installs a copy. See [Data directory and copies](#data-directory-and-copies).

## Environment variables

Both binaries read these at startup unless a row says otherwise. Defaults are the values in `kernel-rs/kernel/src` and `kernel-rs/konae/src`.

| Variable | Default | Meaning |
| --- | --- | --- |
| `KONAE_KERNEL_PORT` | `8787` (`8790` under `bun run dev:local`, `8796` under `konae dev`) | Port the Kernel listens on. |
| `KONAE_EXECUTION_MODE` | `live` | Set to `test` for a loopback Kernel that records test effects and disables installation copies. Test mode requires a loopback `KONAE_BIND`. |
| `KONAE_LISTEN_FD` | unset | Unix TCP listener inherited from a supervisor. The numeric bind address and port must match. |
| `KONAE_BIND` | `127.0.0.1` (`0.0.0.0` in both images) | Address the Kernel listens on. |
| `KONAE_DATA_DIR` | `/data` (`/kernel` in the `kernel` image, `data/kernel-local` under `bun run dev:local` and `bun run kernel`) | Data directory. See [Data directory and copies](#data-directory-and-copies). |
| `KONAE_FUNCTIONS_RUNNER` | The packaged runner for the selected kind, when installed | Absolute path to the operator-installed function worker. |
| `KONAE_FUNCTIONS_RUNNER_KIND` | `wasm` | Selects StarlingMonkey. Set to `deno` for deno_core. An installed preparer checks function initialization for both runners. |
| `KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION` | `8` | Maximum admitted function requests per Deployment. The installation-wide cap remains `KONAE_FUNCTIONS_ADMISSION`. |
| `KONAE_FUNCTIONS_PREPARER` | `/usr/local/lib/konae/functions-prepare` when installed | Absolute path to the matching Rust preparer. Required to serve function apps with Wasm. |
| `KONAE_FUNCTIONS_WASM_CACHE` | `$KONAE_DATA_DIR/.konae/wasm-cache` in the images | Absolute path to the operator-owned native component cache. A Kernel process checks the SHA-256 of a component when it first uses the file and again when the file's identity, size or times change. |
| `KONAE_FUNCTIONS_WASM_CACHE_BYTES` | `4294967296` | Maximum native cache size and in-flight reservation budget. |
| `KONAE_FUNCTIONS_CGROUP` | unset | Writable cgroup v2 subtree for strict deno_core workers. |
| `KONAE_FUNCTIONS_UID` / `KONAE_FUNCTIONS_GID` | `10002` in both images | Separate worker identity. The Kernel refuses to start the configured runner if either value matches its own identity or the required capabilities are missing. |
| `KONAE_FUNCTIONS_DEVELOPMENT` | unset | Set to `1` for loopback development only. Uses RSS polling instead of production containment. |
| `KONAE_FUNCTIONS_INSTANCES` | `8` | Maximum number of worker processes for the installation. |
| `KONAE_FUNCTIONS_APP_SLOTS` | `2` | Maximum number of worker processes for one Deployment. Worker reservations queue in arrival order, and mutating Functions with Actions use at most half the Deployment's slots (1 to 4) at once so reads keep headroom. A slow request body holds one slot until its deadline. |
| `KONAE_FUNCTIONS_ADMISSION` | `64` | Maximum number of authenticated, rate-limited function requests admitted at once, including requests waiting for a body or a worker. |
| `KONAE_EXTRACT_BIN` | `konae-extract` on PATH | Absolute path to the [document extractor](./guides/extract-text-from-files.md#read-a-page-range). Set it where OCR runs, in the sidecar when using one. |
| `KONAE_BACKGROUND_FILE` | unset | Absolute path to the installation's [background grants](#let-a-trusted-app-process-work-after-sign-out). No grants by default. |
| `KONAE_PROCESSING_TIMEOUT_MS` | Functions timeout | Maximum duration in milliseconds for Intake and background invocations. Set 1 to 300000. A grant can lower it per app. |
| `KONAE_FUNCTIONS_TIMEOUT_MS` | `1000` | Deadline for HTTP and cron invocations, including queueing, body upload, worker initialization and handler execution. Intake and background work inherit this value unless configured separately. |
| `KONAE_OTLP_TRACES_ENDPOINT` | unset | Full OTLP/HTTP traces URL. When set, the Kernel exports sampled function traces as JSON. The Kernel refuses an invalid URL at startup and does not follow redirects. |
| `KONAE_OTLP_TRACES_HEADERS` | unset | JSON object of HTTP header names and values for the collector. The Kernel does not log header values. |
| `KONAE_OTLP_TRACES_SAMPLE_RATE` | `1` | Trace sampling rate from `0` to `1`. Sampling affects export only. Usage and local event capture keep their own records. |
| `KONAE_FUNCTIONS_IDLE_MS` | `60000` | Idle time before the Kernel retires a worker. |
| `KONAE_SETUP_KEY` | `local-development-key` | `konae` only. The setup key that creates the first owner. `konae login` reads the same variable on the machine that runs it. Later owners need an invitation code; see [Owner admission](#owner-admission). An empty value counts as unset. |
| `KONAE_EDITOR_DIR` | unset (`/usr/local/share/konae/editor` in the `konae` image) | `konae` only. Folder that `bun run build` writes. Konae answers every GET and HEAD on the host of `KONAE_PUBLIC_ORIGIN` with it, except `/mcp`, `/_konae`, `/oauth` and `/.well-known`. Use a build directory that only the operator can change. Konae checks for a readable `index.html` inside the build before opening the data volume. Set an empty value to start without the editor. Konae serves links only when they resolve inside the build directory. |
| `KONAE_ALLOW_DEFAULT_KEY` | unset | `konae` only. Set to `1` to let Konae start on a non-loopback address with the development setup key. Compose sets it for the local stack. |
| `KONAE_CONFIRM_SCHEMA` | unset | `kernel` only. The confirmation of a schema change that loses data, as the Kernel printed it, for the app folder it opens at startup. It fits only the plan it came from. |
| `KONAE_ACCOUNT_VERIFICATION` | `local` | `required` makes new owner and app accounts prove their email before they are active, and moves accounts that never verified to pending with their sessions revoked. `local` keeps unverified signup for development. See [Verified accounts](#verified-accounts). |
| `KONAE_MAIL_TRANSPORT` | unset (`development` under `bun run dev:local` and `konae dev`) | How email leaves: `resend`, `smtp` or `development`. Every transport sends through the queue in `konae.sqlite`. `development` appends each message to `mailbox.jsonl` in the data directory; `konae dev` writes test mail to `.konae/kernel/mail-testbox.jsonl`. Unset means no email, so signup under required verification, recovery and invitations are refused. See [Account email](#account-email). |
| `KONAE_MAIL_FROM` | `Konae <konae@localhost>` for `development`; required otherwise | Sender address, such as `Konae <no-reply@mail.example.com>`. The sender preflight checks its domain. |
| `KONAE_MAIL_SECRET` | unset | Secret of at least 32 characters from which the Kernel derives the key that encrypts queued links. When it is unset, `konae` derives the key from `KONAE_SETUP_KEY` and refuses to start `resend` or `smtp` while that is the development default. The `kernel` server and its app commands create or reuse the owner-only `mail-key` file in the data directory, including when an operator runs `kernel import` on a Konae volume. They use that key when `KONAE_MAIL_SECRET` is unset. |
| `KONAE_RESEND_API_KEY` | unset | Resend API key for `resend`. A sending-only key is enough to send. |
| `KONAE_RESEND_DOMAINS_KEY` | `KONAE_RESEND_API_KEY` | Resend key that can list domains, for the sender preflight. Set it when the sending key has `sending_access` only. |
| `KONAE_RESEND_WEBHOOK_SECRET` | unset | The `whsec_` signing secret of the Resend webhook that posts to `/_konae/mail/resend-events`. Unset means the route answers 404 and jobs stop at accepted. |
| `KONAE_RESEND_API_URL` | `https://api.resend.com` | Resend API base URL. Tests point it at a local server. |
| `KONAE_SMTP_HOST` | unset | SMTP server for `smtp`. |
| `KONAE_SMTP_PORT` | `587`; `465` with `implicit`; `25` with `none` | SMTP port. |
| `KONAE_SMTP_TLS` | `starttls` | `starttls` requires STARTTLS on a plain connection, and `implicit` uses TLS from the first byte. `none` is accepted only for a loopback host. |
| `KONAE_SMTP_USERNAME`, `KONAE_SMTP_PASSWORD` | unset | SMTP credentials. Set both or neither. |
| `KONAE_MAIL_LIMIT_RECIPIENT_PER_MINUTE` | `3` | Account email requests one address may receive per minute. |
| `KONAE_MAIL_LIMIT_RECIPIENT_PER_DAY` | `10` | Account email requests one address may receive per 24 hours. |
| `KONAE_MAIL_LIMIT_OWNER_PER_DAY` | `100` | Account emails the apps of one owner may queue per 24 hours. `kernel` has no owners and does not apply it. |
| `KONAE_MAIL_LIMIT_APP_PER_DAY` | `100` | Account emails one Deployment may queue per 24 hours. |
| `KONAE_MAIL_LIMIT_INSTALLATION_PER_DAY` | `1000` | Emails of every kind, account email and notices, the installation may queue per 24 hours. Keep it at or below the provider's contracted limit. |
| `KONAE_MAIL_LIMIT_CLIENT_PER_HOUR` | `20` | Account email requests one client address may make per hour. |
| `KONAE_MAIL_LIMIT_NOTIFY_APP_PER_DAY` | `200` | Notices one Deployment may queue per 24 hours. |
| `KONAE_MAIL_LIMIT_NOTIFY_OWNER_PER_DAY` | `500` | Notices the apps of one owner may queue per 24 hours. `kernel` does not apply it. The old names `KONAE_MAIL_LIMIT_CREATOR_PER_DAY` and `KONAE_MAIL_LIMIT_NOTIFY_CREATOR_PER_DAY` are refused at startup with the new one. |
| `KONAE_MAIL_LIMIT_NOTIFY_RECIPIENT_PER_DAY` | `50` | Notices one address may receive from one Deployment per 24 hours. |
| `KONAE_MAIL_WORKER_INTERVAL_MS` | `5000` | How long the mail worker waits after a pass fails or leaves due work. The minimum is 50 ms. With nothing due, the worker waits for new work or for the next deadline, and it looks at the queue at least once a minute while a deadline is pending. The next check of a refused sender counts as a deadline. A Kernel in local test mode never waits longer than the interval, because `konae test` commands queue email from their own process. |
| `KONAE_CALLS_PER_MINUTE` | `20` | Calls one app's call actions may queue in any 60 seconds, from 1 to 10000. The Kernel sends them from the app database. [Calls between apps](./reference/routes-and-calls.md#calls-between-apps) |
| `KONAE_FILES_MAX_COUNT` | `10000` | Maximum file entries per Deployment. Set an integer from 1 through 20000. The byte quota and 32 MiB export index limit still apply. Match the count on recovery targets before importing. |
| `KONAE_FILES_QUOTA_BYTES` | `20971520` (20 MiB) | Bytes the files of one Deployment may hold together. An upload past it is refused with the configured number, and so is an import whose files exceed it. |
| `KONAE_FILE_MAX_BYTES` | `2097152` (2 MiB) | Bytes one file may hold. It must be below 8 GiB and must not exceed `KONAE_FILES_QUOTA_BYTES`, or the Kernel refuses to start. A browser upload sends the file in one request. An owner's transfers over MCP, exports among them, move in 4 MiB blocks, and `files.list` and copies read in 64 KiB blocks, so a larger file takes more calls there. The proxy in front of `/mcp` must accept bodies of about 5.4 MiB. |
| `KONAE_SQLITE_HEAP_BYTES` | Half the lowest value detected at startup among physical RAM and visible Linux cgroup limits. 256 MiB when unknown | Ceiling on the memory SQLite may hold across every app of the process. A statement can fail with SQLite's out-of-memory error and the process can keep serving. See [SQLite memory](./limits.md#sqlite-memory). The figure is one for the whole process, so while one statement holds SQLite at the ceiling, other apps' statements can fail with out-of-memory too. The installation's own stores, owner sign-in and the mail queue, share the figure. The Kernel refuses to start on a value that is not a whole number of bytes above 0. |
| `KONAE_S3_BUCKET` | unset | The live file bucket. File bytes go under `<app id>/<file id>` at the bucket root. Unset keeps file bytes in each app folder's `data/files/`. Legacy copy settings also use this bucket when no `KONAE_COPY_S3_*` settings are set. This file-only setting does not protect databases, accounts or sources. Installation recovery uses `KONAE_STORAGE_*`. See [File bytes in a bucket](#file-bytes-in-a-bucket). |
| `KONAE_S3_ENDPOINT` | unset | S3 endpoint URL of `KONAE_S3_BUCKET`. |
| `KONAE_S3_REGION` | `us-east-1` | S3 region. |
| `KONAE_S3_ACCESS_KEY`, `KONAE_S3_SECRET_KEY` | required with `KONAE_S3_BUCKET` | The key pair for the bucket. |
| `KONAE_S3_PATH_STYLE` | `1` | `1` addresses the bucket as `<endpoint>/<bucket>`, `0` as `<bucket>.<endpoint host>`. |
| `KONAE_STORAGE_SECRET` | required for installation storage | Encryption secret of at least 32 bytes. Keep the same secret for recovery. See [Installation storage in S3](#installation-storage-in-s3) for the verified scope. |
| `KONAE_STORAGE_S3_BUCKET`, `KONAE_STORAGE_S3_ENDPOINT` | required for installation storage | Existing private bucket and its S3 endpoint. |
| `KONAE_STORAGE_S3_ACCESS_KEY`, `KONAE_STORAGE_S3_SECRET_KEY` | required for installation storage | Credentials for that bucket. |
| `KONAE_STORAGE_S3_REGION` | `us-east-1` | Region of the storage bucket. |
| `KONAE_STORAGE_S3_PATH_STYLE` | `1` | Set to `0` to address the bucket by hostname. |
| `KONAE_APP_IDLE_SECONDS` | `60` | Close idle app resources on the next sweep (normally within 5 seconds). On disk, expire pooled SQLite connections. With installation storage, wait for the last operation, drain Usage, close the four stores and release owned leases. Disk-only app folders remain intact. Set `0` to keep idle apps open. The Kernel still closes an app that stopped after a storage failure, and the next request reopens it from S3. The Functions worker timeout and legacy single-app writer policy remain independent. |
| `KONAE_STORAGE_CACHE_BYTES` | `21474836480` | Maximum total bytes of closed SQLite images and receipts for [installation storage](#installation-storage-in-s3). Set `0` to retain none. |
| `KONAE_STORAGE_RESERVE_BYTES` | `0` | [Free disk space target](#check-storage-pressure) in bytes. The Kernel can evict closed SQLite images until it meets the target or exhausts the cache. |
| `KONAE_STORAGE_SWEEP_SECONDS` | `86400` | How long an object that nothing names stays before [the sweep](#restore-points-in-the-bucket) removes it. Set `0` to keep every object. |
| `KONAE_STORAGE_PUBLISHED_BUILDS` | unset | For the layout of 0.29. Comma-separated app IDs or `*` to [store exact builds](#keep-exact-published-artifacts-in-installation-storage) with new publications. Existing build references persist. |
| `KONAE_LIVE_RESTORE_DIR` | unset | Private directory for the optional [single-app restore socket](#restore-one-running-app) on Unix. The service and command must use the same path. |
| `KONAE_STORAGE_LEASE_SECONDS` | `15` | [Writer lease duration](#writer-leases-in-s3) in seconds, from 15 to 300. The serving Kernel renews installation and app leases on demand under `KONAE_STORAGE_*`. Legacy `KONAE_DURABILITY_*` writers renew periodically. |
| `KONAE_STORAGE_REVALIDATE_SECONDS` | `5` | How long the Kernel can reuse a verified database head before the next protected read checks S3. Set an integer from 1 to 300. |
| `KONAE_STORAGE_MODE` | unset | Set to `disk-async` for the experimental [disk mode](./disk-async.md). Unset keeps synchronous S3 storage when the other storage variables are present. The Kernel refuses any other value. |
| `KONAE_STORAGE_S3_SCOPE` | `all` | What `disk-async` replicates: `all`, `databases` or `assets`. Only `all` supports a full restore. |
| `KONAE_STORAGE_DURABLE_ACTIONS` | unset | Comma-separated `app/action` pairs that [wait for a verified point](./disk-async.md#require-s3-for-selected-actions) on direct runtime calls and HTTP Function POSTs. Requires `disk-async` and scope `all`. |
| `KONAE_STORAGE_SYNC_SECONDS` | `60` | Seconds between the end of one `disk-async` replication and the start of the next, from 1 to 86400. |
| `KONAE_STORAGE_AUTHORITY_DIR` | required for `disk-async` | Persistent directory outside the data volume that records the current writer and revocations. |
| `KONAE_STORAGE_VOLUME_ID` | unset | Volume ID from the provider. Set it before enrollment. `disk-async` refuses to start if it changes later. |
| `KONAE_STORAGE_BOOTSTRAP` | `0` | Set to `1` for first adoption, then remove it. Recovery uses the existing confirmed state. |
| `KONAE_DURABILITY_APP_ID` | unset | Published app whose confirmed state the Kernel records in S3. See [Recover a published app](app-recovery.md). |
| `KONAE_DURABILITY_BOOTSTRAP` | unset | Set to `1` on the first start that enrolls an existing app. Remove it for later starts and recovery. |
| `KONAE_DURABILITY_SECRET` | required for app recovery | Encryption secret of at least 32 bytes. The replacement Kernel needs the same secret. |
| `KONAE_DURABILITY_S3_BUCKET`, `KONAE_DURABILITY_S3_ENDPOINT` | required for app recovery | Existing bucket and S3 endpoint for the app's recovery repository. |
| `KONAE_DURABILITY_S3_ACCESS_KEY`, `KONAE_DURABILITY_S3_SECRET_KEY` | required for app recovery | Credentials for the recovery repository. |
| `KONAE_DURABILITY_S3_REGION` | `us-east-1` | Region of the recovery bucket. |
| `KONAE_DURABILITY_S3_PATH_STYLE` | `1` | Set to `0` to address the recovery bucket by hostname. |
| `KONAE_COPY_DIR` | unset | Directory, on another disk, that receives scheduled copies of the data directory. It must be outside `KONAE_DATA_DIR`. |
| `KONAE_COPY_S3` | `1` with installation storage, unset otherwise | `1` sends scheduled copies to `copies/`. Installation storage uses its own bucket, and keeps [restore points](#restore-points-in-the-bucket) there instead when it has one folder per app. In local mode, copies use the dedicated `KONAE_COPY_S3_*` settings or fall back to `KONAE_S3_*`. |
| `KONAE_COPY_S3_BUCKET` | unset | Bucket for remote copies and their revocation records. Set with `KONAE_COPY_S3_ENDPOINT`, `KONAE_COPY_S3_ACCESS_KEY` and `KONAE_COPY_S3_SECRET_KEY`. The live file store still follows `KONAE_S3_BUCKET`. |
| `KONAE_COPY_S3_ENDPOINT` | unset | Endpoint for the dedicated copy bucket. |
| `KONAE_COPY_S3_REGION` | `us-east-1` | Region for the dedicated copy bucket. |
| `KONAE_COPY_S3_ACCESS_KEY`, `KONAE_COPY_S3_SECRET_KEY` | required with `KONAE_COPY_S3_BUCKET` | Credentials for the dedicated copy bucket. |
| `KONAE_COPY_S3_PATH_STYLE` | `1` | `1` addresses the copy bucket as `<endpoint>/<bucket>`, `0` as `<bucket>.<endpoint host>`. |
| `KONAE_COPY_INTERVAL_SECONDS` | `3600` | Seconds between copies when a copy target is set. Disk-only installations copy at startup. With S3 storage, a new target waits one interval. Restarts reuse the saved schedule and run overdue copies. |
| `KONAE_COPY_HEALTH_DIR` | `$KONAE_DATA_DIR/.copy-health` | Directory for per-target attempt records and verified restore receipts. |
| `KONAE_COPY_STAGE_BYTES` | available staging space | Upper bound in bytes for the local staging area of a copy. Available disk space can lower the bound. |
| `KONAE_COPY_READERS` | `512` | Maximum number of open file readers the Kernel can hold while preparing a copy. |
| `KONAE_COPY_SECRET` | `KONAE_STORAGE_SECRET` with installation storage, unset otherwise | Secret of at least 32 bytes. It encrypts S3 copies with AES-256-GCM and signs their manifests and revocation entries. Supply the same secret for restore. Ordinary directory copies are unencrypted and unsigned. |
| `KONAE_COPY_V3_DIR` | unset | Local block-copy repository outside the data directory. The path ends in `copies-v3/<32 lowercase hex digits>`. Requires `KONAE_COPY_SECRET`. |
| `KONAE_COPY_V3_S3` | unset | 32-digit lowercase hex ID for a block-copy repository in the configured copy bucket. Use a different ID for each repository. Requires `KONAE_COPY_SECRET`. |
| `KONAE_COPY_V3_SECRET` | derived from `KONAE_COPY_SECRET` | Optional data secret for new v3 blocks. Use at least 32 bytes. |
| `KONAE_COPY_V3_PREVIOUS_SECRETS` | unset | JSON array of earlier v3 data secrets. Keep the secrets needed to read retained copies. Each secret needs at least 32 bytes. |
| `KONAE_TRUSTED_PROXIES` | unset | Comma-separated proxy IP addresses whose `X-Forwarded-For` header the Kernel trusts for rate limiting. CIDR ranges are refused. |
| `KONAE_DOMAIN` | unset | Derives the installation's hosts from one domain (ADR-0014). The public origin, and on `konae` the MCP origin, become `<scheme>://app.<domain>`, and the app suffix becomes `<domain>`. Each of `KONAE_PUBLIC_ORIGIN`, `KONAE_MCP_ORIGIN` and `KONAE_HOST_SUFFIX` still wins when it is set. The Kernel refuses to start when `KONAE_PUBLIC_ORIGIN` or `KONAE_MCP_ORIGIN` has the bare domain as its host, because the home and path addresses answer there. The local stack sets `localhost` with port `8080`. |
| `KONAE_SCHEME` | `http` for `localhost`, `https` otherwise | Scheme of the derived origins, `http` or `https`. Read only with `KONAE_DOMAIN`. Any other value stops the Kernel. |
| `KONAE_PUBLIC_PORT` | unset | Port appended to the derived origins, such as `8080`. Read only with `KONAE_DOMAIN`. A value that is not a port number stops the Kernel. |
| `KONAE_PUBLIC_ORIGIN` | `http://localhost:8080`, or `<scheme>://app.<domain>` with `KONAE_DOMAIN` | Origin used to build app addresses. Its scheme and port are copied onto each app hostname, and an `https://` origin makes OAuth metadata use HTTPS. `bun run dev:local` and `konae dev` set `http://localhost:<port>`. |
| `KONAE_HOST_SUFFIX` | `localhost`, or `<domain>` with `KONAE_DOMAIN` | Domain appended to new app hostnames, as in `<slug>.localhost`, or `<slug>-a1b2c3.localhost` when the slug is taken. |
| `KONAE_MCP_ORIGIN` | unset, or the public origin with `KONAE_DOMAIN` | `konae` only. Public origin of the owner's MCP, without a path, when it differs from the hosting origin. OAuth discovery advertises it. |
| `KONAE_DNS_RESOLVER` | the first `nameserver` in `/etc/resolv.conf` | The resolver, as an IP address with an optional port, that the Kernel asks for a custom domain's TXT record `_konae.<hostname>` (ADR-0014). |
| `KONAE_SCHEDULE_MIN_SECONDS` | unset | For tests only. Runs every scheduled action once every this many seconds, 1 to 300, instead of at its declared times, so a test can watch a run. The Kernel refuses to start with it unless `KONAE_BIND` is a loopback address. |
| `KONAE_CLERK_ISSUER`, `KONAE_CLERK_JWKS_FILE`, `KONAE_CLERK_AUTHORIZED_ORIGINS`, `KONAE_CLERK_BETA_SUBJECTS`, `KONAE_CLERK_PUBLISHABLE_KEY` | unset | `konae` only. The optional Clerk sign-in for owners. Unset keeps it off. [Owner sign-in with Clerk](./clerk-owner-access.md) describes each. |
| `KONAE_GOOGLE_CLIENT_ID`, `KONAE_GOOGLE_CLIENT_SECRET` | unset | Not read. A Kernel that finds either set prints a warning and starts. Each app's owner sets the app's own Google client in Settings > Access > Users or with `secret_set` and `use: "google"`. |
| `KONAE_GOOGLE_TEST_ISSUER` | unset | Points Google sign-in at a local fake issuer (`<base>/authorize`, `/token`, `/jwks`) for development; `bun run scripts/fake-google.ts` is one. Only a development build with a local HTTP public origin reads it, and a release build refuses to start with it set. |

Konae refuses to start when `KONAE_SETUP_KEY` is unset or equal to `local-development-key` and either of these holds, unless `KONAE_ALLOW_DEFAULT_KEY=1`:

- `KONAE_BIND` is not a loopback address (`localhost`, `127.0.0.1`, `::1` or another loopback IP).
- The host in `KONAE_PUBLIC_ORIGIN` or `KONAE_MCP_ORIGIN` is not `localhost`, a `*.localhost` name or a loopback IP.

The editor, the `konae` CLI, the test configurations and an exported folder read these:

| Variable | Read by | Default | Meaning |
| --- | --- | --- | --- |
| `KONAE_EDITOR_PORT` | `dev:local` | `4173` | Port of the Vite editor. |
| `KONAE_DEV_AUTO_LOGIN` | `dev:local` | enabled | Signs a browser without an owner session in as `dev@konae.local`, using the normal owner auth endpoints. Credentials stay in `<data dir>/.env.dev-owner`, which Vite refuses to serve. Requires the editor and Kernel on loopback. Set `0` to test manual sign-in, required email verification or Clerk. |
| `KONAE_KERNEL_URL` | `dev:local`, `vite.config.ts` | `http://127.0.0.1:<kernel port>` under `dev:local`, `http://127.0.0.1:8787` for plain `bun run dev` | The Konae the editor proxies `/mcp`, `/_konae`, `/oauth` and `/.well-known` to. |
| `KONAE_MCP_TOKEN` | `konae` CLI | unset | Bearer token for every command that needs a credential. When unset, the CLI reads `<folder>/.konae/credentials.json`. |
| `KONAE_KERNEL_BIN` | `konae dev`, `sql`, `events` | unset | A `kernel` binary built from this checkout. `dev` runs it instead of compiling one with `cargo`. |
| `KONAE_URL` | `konae login` | `http://localhost:4173` | Installation that `login` signs in to, and saves in `.konae/credentials.json`. `--url` overrides it. Every other remote command talks to `--url` or the installation that file saved. |
| `KONAE_EMAIL`, `KONAE_PASSWORD` | `konae login` | unset | Credentials for CLI password login, which creates a 24-hour delegated token, capped at one hour under Clerk. `login --browser` reads neither and signs in through the browser instead. |
| `KONAE_SETUP_KEY` | `konae login` | unset | The setup key, needed only to create an installation's first owner. |
| `KONAE_INVITATION_CODE` | `konae login` | unset | Invitation code that creates the owner account when it does not exist yet. Under required verification, add `--verify-from <data folder>/mailbox.jsonl` on a local Konae to answer the emailed link in the same run. |
| `KONAE_EDITOR_URL` | `playwright.local.config.ts` | `http://127.0.0.1:4176` | Editor the local end-to-end suite opens. When set outside CI, the suite reuses a server that is already running. |
| `KONAE_TEST_KERNEL_PORT` | `playwright.local.config.ts` | `8794` | Kernel port for the local end-to-end suite. |
| `KONAE_TEST_HISTORICAL_RESTORE_STOP_AFTER_STORE` | Kernel tests and builds with the `testing` feature | unset | Interrupts a historical restore after publishing the given number of stores, so tests can check how it resumes. |
| `KONAE_PORT` | an exported folder's `compose.yaml` | `8787` | Port on `127.0.0.1` the folder's Kernel publishes, read from its `.env`. |
| `KONAE_KERNEL_IMAGE` | an exported folder's `compose.yaml` | unset | The Kernel image to run, such as `ghcr.io/danibram/konae-kernel:<version>`. Compose refuses to start without it. |

### Managed build worker

Follow the [worker setup guide](../ops/build-worker/README.md) to install and start the service. These are the defaults in the supplied unit and the settings the Projects server reads.

| Variable | Default | Meaning |
| --- | --- | --- |
| `KONAE_MANAGED_BUILDS` | unset on Projects, `1` in the worker unit | Set to `1` on Projects to accept managed builds. The worker keeps it enabled to finish jobs already queued. |
| `KONAE_REVIEW_DOMAIN` | `review.localhost` on a loopback installation | Dedicated wildcard suffix for opening reviewed builds. Route its HTTPS traffic to Projects and keep it outside the owner and published app hosts. |
| `KONAE_BUILD_CLI` | `/usr/local/lib/konae/build-cli` | Absolute path to the matching release CLI. |
| `KONAE_BUILD_WORK_DIR` | `/run/konae-build-worker/work` | Absolute path to the worker's private scratch directory. |
| `KONAE_BUILD_TOOLCHAIN_DIR` | `/usr/local/share/konae/build-cache` | Absolute path to the operator-owned, verified toolchain cache. |

To populate a cache on a staging host, point `KONAE_CACHE_DIR` at it and run `konae build-profile --json --verify-toolchain`. Inside the worker sandbox, the launcher sets `KONAE_CACHE_DIR` to the mounted toolchain and `KONAE_BUILD_CACHE_DIR` to the job's npm cache. It sets `KONAE_BUILD_TOOLCHAIN_OFFLINE` to `1` to require cached tools and points `KONAE_BUILD_REGISTRY_SOCKET` at the job's package registry socket.

## Supervise a Kernel update

Run `python3 ops/rollout.py ACTION CONFIG STATE` from the repository root on the operator host. Keep both paths private, outside the web root. Use the same state file for every action on an installation. The controller locks that path and writes reports by atomic replacement. Keep the supervisor responsible for exclusive volume ownership and for enforcing the expected source digest at the moment it switches.

The JSON configuration names `previous` and `candidate` as exact image references ending in a SHA-256 digest, `architecture` as `amd64` or `arm64`, `probes` as the array used by `ops/verify-deployment.py`, and `commands` as a map of argument arrays. Supply trusted installation programs for the following commands. Each must exit zero only on success.

| Command | Arguments appended by the controller | Required behavior |
| --- | --- | --- |
| `running` | None | Print the active pinned reference. Print `stopped` only after confirming the service is down. |
| `preflight` | Source, target, architecture | Check the supervisor configuration, volume, recoverable keys, restore point, free space and both local image digests. Fetch missing images before stopping anything. |
| `rehearse` | Previous, candidate, architecture, report path | Run the image round trip and capacity suite on an isolated Linux Docker worker. Use `["bash","tests/smoke/rehearse-images.sh"]` there. |
| `apply`, `rollback` | Expected source, target | Reject a changed source, drain and stop the sole writer, then start the target and wait for readiness. |
| `quiescent` | Candidate, previous | Prove that the failed candidate has released the volume and writer lease before recovering a stopped service. |
| `observe` | Target, seconds | Watch external errors, latency and the active digest for the full 300 seconds. Fail on any breach. |

Run `check` for a baseline, then `rehearse` while the old version serves traffic. The rehearsal first checks the upgrade, a second boot of the candidate and the rollback. If either transition requires sign-in, the operator drill stops before the load tests. Exit code 3 from the rehearsal command reports this case. Release qualification still measures the candidate. For a compatible pair the rehearsal runs both images in alternating order five times at 1, 100 and 1,000 additional apps. It also checks 30 handoffs of the extracted candidate binary. The Installation recovery workflow accepts `supervised=true` to test 100 handoffs on Ubuntu with systemd, Podman, crun and Caddy. It checks queued writes and switches the editor in both directions while the same container serves traffic. Test socket inheritance and queued requests separately through the installation's own supervisor and proxy before enabling this route. The operator's preflight must check that result. A release report for another installed digest cannot authorize a switch.

Use `apply` within 24 hours with the same configuration. A broken baseline, lost session, slow neighbor or failed reverse transition blocks activation. Use a scheduled maintenance procedure for a first transition that requires sign-in again. Check `status` after any interruption. A failed probe after activation leaves the candidate in place. Investigate before requesting `rollback`, which accepts only the rehearsed pair and checks ownership again. Keep the old image, editor assets and recovery point until the observation window closes.

## Measure two apps on the same writer

Build the release binary. Install [RustFS and `mc`](../README.md#tests) on the test host. The helper starts a temporary loopback bucket and the test creates two synthetic apps with separate accounts. Run this on a test volume with room for the publications and their recovery histories.

```sh
cargo build --manifest-path kernel-rs/Cargo.toml --release --locked --bin konae
TOKIO_WORKER_THREADS=2 python3 tests/smoke/with-rustfs.py --isolate-cpus \
  python3 tests/smoke/operating-capacity.py kernel-rs/target/release/konae \
  --delay-ms 30 --dormant 1 --report capacity.json
```

The test runs one writer, eight writers and a client alternating 32 KiB and 1 MiB uploads with private downloads. A second app reads every 25 ms, with 500 arrivals per phase. Latency starts at the scheduled arrival. The nested `dispatch` distribution shows how long the load generator took to start each request. The test records every mutation attempt and compares the keys, actors and file references before and after restart. A failed request, duplicate, missing row or dormant app access fails the run.

Compare `neighborP95Ratio` with the idle sample in the same run. Check `alphaHeadPuts` and `writesPerHeadPut` for batching. The report sets `ok` to false if the idle p95 reaches 10 ms or a loaded p95 reaches 1.20 times the idle p95. Pass `--enforce` to make these failures exit nonzero. Short PR runs exercise the workload without qualifying the binary. A release uses [another rule](./releasing.md#how-the-workflow-builds-it), which compares two versions on the same worker.

On Linux workers with enough cores, `--isolate-cpus` runs the Kernel on a separate CPU set from RustFS and the load generator. The reader runs in its own process so the simulated store and the writers cannot hold its Python interpreter lock. The report lists the server CPUs, reader CPU and remaining generator CPUs. A null `serverCpus` means the processes shared the worker. Compare trials with the same placement and inspect any failures before promotion.

The report separates HTTP time from the delay before dispatch. The loopback drill sets `KONAE_TEST_TIMING` to `1` on a test process bound to `127.0.0.1`. Its runtime responses include `Server-Timing` values for installation admission, routing, caller lookup, action handling and final checks. Leave that setting off on a serving installation. The upload report measures reservation, the object PUT, the interval from the object store response to confirmation, and download. Percentiles of separate phases do not add up to the percentile of a whole request.

If the generator takes at least 2.5 ms at p95 to dispatch a phase, the image comparison records the inconclusive result and retries once. A second delay blocks promotion. The nightly job measures 1, 100 and 1,000 extra publications and tests route selection with up to 10,000 catalog entries. Use its `full` input for 10,000 complete publications on a worker with enough disk space.

Two more uploads isolate the source of a stall. The first stops one private object PUT until another app finishes a read. The second stops a PUT to the shared installation head for at least 250 ms. Inspect `installationProbe.readCompletedDuringHold` and `neighborMs` together. This probe captures a shared publication during the upload. A background operation could also write that head. Both probes release the gate on failure.

## Read next

- [Receive files over FTPS](./ftps.md)
- [Installation store inventory](./reference/store-inventory.md)
- [Recover a published app from S3](./app-recovery.md)
- [Owner sign-in with Clerk](./clerk-owner-access.md)
- [Konae architecture](./architecture.md)

# Recover a published app from S3

Keep one published app in an S3 repository so a new Kernel can reopen it at its latest confirmed state after the old Kernel's local volume is lost.

App recovery protects one app and opens only its latest confirmed point. To recover the whole installation, or to return to an earlier point, use an [installation copy](operate.md#data-directory-and-copies) instead.

This page describes the legacy single-app `KONAE_DURABILITY_*` configuration. [Installation storage](operate.md#installation-storage-in-s3) uses `KONAE_STORAGE_*`; the two configurations cannot be combined.

Either Kernel binary can protect one published app with a business SQLite database. The S3 repository holds encrypted database changes, published sources, app accounts, applied permissions, secrets and indexed file bytes.

New recovery points omit generated files in `dist/` and `server/`. The recovered app waits for its published build to be reconstructed before serving. Follow [Rebuild a recovered publication](operate.md#rebuild-a-recovered-publication). Older points that include artifacts retain their hash checks.

## Steps

The operator sets up the repository once, enrolls the app, and replaces the Kernel when its volume is lost.

1. **Provision the bucket.** Create a private S3 bucket that supports conditional writes with ETags. Give the Kernel credentials that can read and write the app's objects under `sqlite-wal/v1/<app-id>/`.
2. **Keep the secret.** Store the encryption secret in your operator's secret store. A replacement Kernel needs the same secret.
3. **Set the repository settings.** See [Configure the repository](#configure-the-repository).
4. **Enroll the app.** See [Enroll the existing app](#enroll-the-existing-app).
5. **Recover after a volume loss.** See [Replace the Kernel after volume loss](#replace-the-kernel-after-volume-loss).

## Configure the repository

The bucket must be private and support conditional writes with ETags. The Kernel's credentials read and write the app's objects under `sqlite-wal/v1/<app-id>/`. A replacement Kernel needs the same encryption secret.


| Setting | Value |
| --- | --- |
| `KONAE_DURABILITY_APP_ID` | The published app's ID. |
| `KONAE_DURABILITY_SECRET` | The encryption secret, at least 32 bytes. |
| `KONAE_DURABILITY_S3_BUCKET` | The existing bucket for the app repository. |
| `KONAE_DURABILITY_S3_ENDPOINT` | The S3 endpoint URL. |
| `KONAE_DURABILITY_S3_ACCESS_KEY`, `KONAE_DURABILITY_S3_SECRET_KEY` | The repository credentials. |
| `KONAE_DURABILITY_S3_REGION` | The S3 region. Defaults to `us-east-1`. |
| `KONAE_DURABILITY_S3_PATH_STYLE` | Defaults to `1` for path-style addresses. Use `0` for bucket hostnames. |

## Enroll the existing app

1. **Check the app and the copy.** Verify that the published app works and that you have a recent [installation copy](operate.md#data-directory-and-copies).
2. **Start with bootstrap on.** Stop the Kernel. Set the repository settings and `KONAE_DURABILITY_BOOTSTRAP=1`. Start the Kernel with the original data directory.
3. **Check the app.** Open the app address. Check that an existing user can sign in, read their rows and open a private file they own.
4. **Turn bootstrap off.** Remove `KONAE_DURABILITY_BOOTSTRAP` from the next start's configuration. The enrolled volume requires its app's durability settings on each start.

## Replace the Kernel after volume loss

1. **Stop the old Kernel.** Stop it if it is still reachable. Prepare an empty data directory on the replacement.
2. **Start the replacement.** Configure the same app ID, S3 repository and encryption secret. Leave `KONAE_DURABILITY_BOOTSTRAP` unset. Start the replacement in its normal server mode. The replacement claims the writer lease and checks the code, database, permissions and files before loading the app. A point without build artifacts leaves it pending reconstruction.
3. **Wait out an old lease.** If startup reports an existing writer, wait for its lease to expire and retry. The old Kernel must stop renewing the lease.
4. **Check before you route traffic.** Once the published build is available and the Kernel serves the app, open it on the replacement. Sign in again and check a known row and a private file. Recovery invalidates app sessions.

## Check it worked

After enrollment, and after recovery and reconstruction on a replacement, an existing user signs in, reads their rows and opens a private file they own. The [recovery drill](./recovery-drill.md) rehearses the whole loss and return.

## How writes are confirmed

The Kernel confirms a Server Action, Function or Files write only after S3 records the recovery point.

When several SQL mutations are waiting to write to the same protected app, the Kernel can publish up to eight in one batch. Each Server Action keeps its own SQLite transaction and result. A single mutation starts as soon as the writer is available. This applies to mutations without a Signal, notification, document issue or subscription.

The Kernel splits the batch at transaction boundaries when the encoded write-ahead log would exceed 64 MiB per segment. If the writer stops during publication, the replacement recovers the commits that the S3 head already includes. A client that lost its response can therefore find its change after recovery. Use an app-level idempotency key for operations a client may retry.

When the Kernel prepares a new recovery point, it reuses encrypted blocks from the last confirmed point. An indexed file with the same ID, size and SHA-256 keeps its block references. So the Kernel can confirm the change without reading that file again from active storage.

Server Action queries and GET Functions with database access read confirmed data from local SQLite. The Kernel checks the current S3 head once before it replies. Responses ready before the check starts can share it. If the Kernel cannot verify the head, or finds that another Kernel took over, it returns HTTP 503.

## Supported operations

The protected app supports Server Action and Function writes, Files, Documents, File Intake, FTPS uploads, and password sign-in and sign-out for existing accounts.

- **Documents.** The Kernel confirms a document request before the renderer starts. After rendering, it publishes the PDF and its ready state together.
- **File Intake.** The Kernel confirms the incoming bytes, version, delivery receipt and pending jobs together. A consumer confirms its SQL effect in the same transaction that marks its job complete.
- **FTPS.** The Kernel confirms the file and its receipt before it sends `226`. A signed-in member can look up a confirmed upload after recovery with its upload ID. Member upload credentials expire on recovery. The encrypted app cut keeps confirmed device credentials and revocations. Configure the FTPS listener and TLS certificate on the replacement before it accepts uploads.

The Kernel refuses these on a protected app:

- new publications and imports
- Owner SQL writes
- permanent account changes
- changes to applied settings
- signed HTTP deliveries

Scheduled work, notices and Calls stay paused.

## Keep installation copies

App recovery opens the latest confirmed point for one app. Scheduled installation copies keep earlier points and include installation state such as the owner catalog. Use an installation copy to recover the full installation or to return to an earlier point. See [Restore an installation](operate.md#restore) and the [storage decision](adr/0021-s3-holds-the-confirmed-sqlite-history.md).

## Read next

- [Recovery drill](./recovery-drill.md)
- [Operate an installation](./operate.md#data-directory-and-copies)
- [Block copies](./reference/block-copies.md)
- [Receive files over FTPS](./ftps.md)

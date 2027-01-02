# Recover a published app from S3

The legacy `KONAE_DURABILITY_*` settings let a replacement Kernel reopen one published app at its latest confirmed state after disk loss.

For a new setup, use [installation storage](./operate.md#installation-storage-in-s3) to protect the installation and its apps. To move an existing single-app setup to that mode, use [Convert legacy app recovery](./operate.md#convert-legacy-app-recovery).

Either Kernel binary can protect one published app with a business SQLite database. The S3 repository holds encrypted database changes, published sources, app accounts, applied permissions, secrets and indexed file bytes.

New recovery points omit generated files in `dist/` and `server/`. The recovered app waits for its published build to be reconstructed before serving. Follow [Rebuild a recovered publication](operate.md#rebuild-a-recovered-publication). Older points that include artifacts retain their hash checks.

## Steps

The operator sets up the repository once, enrolls the app, and replaces the Kernel when its volume is lost.

1. **Provision the bucket.** Create a private S3 bucket on a [store that enforces conditional writes](operate.md#stores-that-enforce-conditional-writes). Give the Kernel credentials that can read and write the app's objects under `sqlite-wal/v1/<app-id>/`.
2. **Keep the secret.** Store the encryption secret in your operator's secret store. A replacement Kernel needs the same secret.
3. **Set the repository settings.** See [Configure the repository](#configure-the-repository).
4. **Enroll the app.** See [Enroll the existing app](#enroll-the-existing-app).
5. **Recover after a volume loss.** See [Replace the Kernel after volume loss](#replace-the-kernel-after-volume-loss).

## Configure the repository

The bucket must be private and its store must enforce conditional writes. The Kernel checks this at each start and exits if the store fails. The Kernel's credentials read and write the app's objects under `sqlite-wal/v1/<app-id>/`. A replacement Kernel needs the same encryption secret.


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

1. Stop the old Kernel if it is still reachable. It can still serve reads until its next lease renewal or write.
2. Prepare an empty data directory. Configure the same app ID, S3 repository and encryption secret. Leave `KONAE_DURABILITY_BOOTSTRAP` unset.
3. Start the replacement normally. It claims the writer lease immediately and checks the code, database, permissions and files.
4. If the recovery point lacks build artifacts, [rebuild the publication](./operate.md#rebuild-a-recovered-publication). Stop the server before running offline commands. If `rebuild` or `storage-convert` reports an active lease, wait for it to expire before retrying.
5. Check the recovered app before routing traffic. Recovery invalidates previous sessions.

## Check it worked

After enrollment, and after recovery and reconstruction on a replacement, an existing user signs in, reads their rows and opens a private file they own. The [recovery drill](./recovery-drill.md) rehearses the whole loss and return.

## How writes are confirmed

The Kernel confirms a Server Action, Function or Files write only after S3 records it. A Function can reuse a valid writer lease. S3 still checks the previous head's ETag when the Kernel publishes the commit with `If-Match`. The legacy and installation modes use the same [grouping and confirmation rules for Server Actions](./operate.md#how-protected-writes-are-confirmed).

When the Kernel prepares a new recovery point, it reuses encrypted blocks from the last confirmed point. An indexed file with the same ID, size and SHA-256 keeps its block references. So the Kernel can confirm the change without reading that file again from active storage.

Server Action queries and GET Functions read confirmed rows from local SQLite. With two seconds or less on the lease, or if ownership is uncertain, the Kernel checks S3 first.

The lease lasts 15 seconds by default. Set `KONAE_STORAGE_LEASE_SECONDS` to change it, even in this legacy mode. If an S3 outage outlasts the lease, the database returns HTTP 503. The Kernel resumes automatically only if the S3 head has stayed unchanged. See [Writer leases in S3](./operate.md#writer-leases-in-s3) for the limits and recovery cases.

## Supported operations

The protected app supports Server Action and Function writes, Files, Documents, File Intake, FTPS uploads, and password sign-in and sign-out for existing accounts.

- **Documents.** The Kernel confirms a document request before the renderer starts. After rendering, it publishes the PDF and its ready state together.
- **File Intake.** The Kernel confirms the incoming bytes, version, delivery receipt and pending jobs together. A consumer confirms its SQL effect in the same transaction that marks its job complete.
- **FTPS.** The Kernel confirms the file and its receipt before it sends `226`. A signed-in member can look up a confirmed upload after recovery with its upload ID. Member upload credentials expire on recovery. The encrypted app cut keeps confirmed device credentials and revocations. Configure the FTPS listener and TLS certificate on the replacement before it accepts uploads.

The single-app configuration refuses these operations:

- new publications and imports
- Owner SQL writes
- changes to secrets and API keys through owner MCP
- permanent account changes
- changes to applied settings
- signed HTTP deliveries

Scheduled work, notices and Calls stay paused.

## Keep installation copies

App recovery opens the latest confirmed point for one app. Scheduled installation copies keep earlier points and include installation state such as the owner catalog. Use an installation copy to recover the full installation or to return to an earlier point. See [Restore an installation](operate.md#restore) and the [storage decision](adr/0018-s3-holds-the-confirmed-sqlite-history.md).

## Read next

- [Recovery drill](./recovery-drill.md)
- [Operate an installation](./operate.md#data-directory-and-copies)
- [Block copies](./reference/block-copies.md)
- [Receive files over FTPS](./ftps.md)

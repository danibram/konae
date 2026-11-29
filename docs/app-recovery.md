# Recover a published app from S3

Use S3 durability to reopen a published app at its latest confirmed state after you lose the Kernel's local volume.

Either Kernel binary can protect one published app with a business SQLite database. The S3 repository holds encrypted database changes, published code, app accounts, applied permissions, secrets, and indexed file bytes. The Kernel confirms Server Action, Function, and Files writes after S3 records the recovery point. When it prepares a new recovery point, it reuses encrypted blocks from the last confirmed point. An indexed file with the same ID, size and SHA-256 keeps its block references, so the Kernel can confirm the change without retrieving that file from active storage.

Server Action queries and GET Functions with database access read confirmed data from local SQLite. The Kernel checks the current S3 head once before replying. Responses ready before the check starts can share it. If the Kernel cannot verify the head or finds that another Kernel took over, it returns HTTP 503.

## Configure the repository

Provision a private S3 bucket that supports conditional writes with ETags. Give the Kernel credentials that can read and write the app's objects under `sqlite-wal/v1/<app-id>/`. Keep the encryption secret in your operator's secret store. A replacement Kernel needs the same secret.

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

1. Verify that the published app works and that you have a recent [installation copy](operate.md#data-directory-and-copies).
2. Stop the Kernel. Set the repository settings and `KONAE_DURABILITY_BOOTSTRAP=1`. Start the Kernel with the original data directory.
3. Open the app address. Check that an existing user can sign in, read their rows, and open a private file they own.
4. Remove `KONAE_DURABILITY_BOOTSTRAP` from the next start's configuration. The enrolled volume requires its app's durability settings on each start.

## Replace the Kernel after volume loss

1. Stop the old Kernel if it is still reachable. Prepare an empty data directory on the replacement.
2. Configure the same app ID, S3 repository, and encryption secret. Leave `KONAE_DURABILITY_BOOTSTRAP` unset. Start the replacement in its normal server mode. The replacement claims the writer lease and checks the code, database, permissions, and files before serving the app.
3. If startup reports an existing writer, wait for its lease to expire and retry. The old Kernel must stop renewing the lease.
4. Open the recovered app on the replacement before routing traffic to it. Sign in again and check a known row and a private file. Recovery invalidates app sessions.

## Supported operations

The protected app supports Server Action and Function writes, Files, Documents, File Intake, FTPS uploads, and password sign-in and sign-out for existing accounts. The Kernel confirms a document request before the renderer starts. After rendering, it publishes the PDF and its ready state together. File Intake confirms the incoming bytes, version, delivery receipt, and pending jobs together. A consumer confirms its SQL effect in the same transaction that marks its job complete.

FTPS confirms the file and its receipt before sending `226`. A signed-in member can look up a confirmed upload after recovery with its upload ID. Member upload credentials expire on recovery. The encrypted app cut preserves confirmed device credentials and revocations. Configure the FTPS listener and TLS certificate on the replacement before it accepts uploads.

The Kernel refuses new publications, imports, Owner SQL writes, permanent account changes, changes to applied settings, and signed HTTP deliveries. Scheduled work, notices, and Calls stay paused.

## Keep installation copies

App recovery opens the latest confirmed point for one app. Scheduled installation copies retain earlier points and include installation state such as the owner catalog. Use an installation copy to recover the full installation or return to an earlier point. [Restore an installation](operate.md#restore) · [Storage decision](adr/0021-s3-holds-the-confirmed-sqlite-history.md)

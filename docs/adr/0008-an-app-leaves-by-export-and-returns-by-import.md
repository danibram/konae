# Export and import move one app

Status: accepted.

An owner can take an app to another machine or rehearse changes against published data. Both operations need the same [app folder](0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md). Multiple export formats would leave owners guessing which one preserves accounts, data and rules.

## Decision

### What crosses the boundary

An idle app can have SQLite images in the [installation cache](0018-s3-holds-the-confirmed-sqlite-history.md#idle-close-and-verified-reuse) and uploads in S3. Copying its working directory can miss both. `project_export` opens the app if necessary and assembles the requested data under the app's locks. Downloading accounts and data requires [`export_data`](0002-browsers-reach-data-through-named-server-actions-and-owners-through-konae.md). The manifest identifies source and publication revisions and gives each component's size and SHA-256.

| Part | Export |
| --- | --- |
| Folder | `konae.json`, saved `app/` sources and published `dist/` and `server/` when present. A draft can be ahead of the release. Importing that snapshot into S3-protected storage also requires the published sources. |
| Data | Separate transfers for database, identity, files and Usage. The business database includes the Calls outbox. |
| Identity | Accounts travel without sessions, email challenges, invitation tokens or entry links. API keys retain their names, scopes and hashes, revoked with reason `import`. The next owner can identify integrations that need new keys. |
| Installation | Owner accounts, credentials, project records, mail jobs, `.konae/` and `data/secrets.sqlite` stay behind. The destination needs its own secrets and [address claims](0014-an-app-answers-on-its-hostname-a-custom-domain-or-a-path.md). |

### Replacement and rollback

For a new app, `release_plan` checks the `initialPackage` transfers, manifest, hashes, SQLite integrity, file ownership and free space before creating a Deployment. Konae assigns the project to the importing owner. A standalone Kernel can start the complete folder under `apps/<id>/`.

For an existing app, `project_import` replaces sources, data or both after a backup. `kernel import` replaces data only. A data import checks the target schema and replaces rows as a set. It preserves destination API keys and sessions for accounts that remain active. When the imported release makes a public app private, Open signup becomes Closed. Under S3 protection `restore-backup` accepts only data backups. See [Import into an existing app](../reference/export-and-import.md#import-into-an-existing-app).

### Local work and cutover

`konae dev` uses local data. Automatic downloads would require production access for every developer. [`konae pull`](../cli.md#pull) stages incoming files and checks local edits before replacement. `--data-only` refreshes the snapshot without changing the source baseline. `dev --reset` imports it after a backup. A pending import blocks `push`.

`rehearse` checks current sources against the immutable snapshot. Its schema confirmation applies only there. `publish` plans against live rows and leaves local rows alone. `push` explicitly replaces published data after a backup.

For a move, pause the origin before the final export and keep it paused while the destination delivers pending calls. `maintenance_set` and `kernel maintenance` persist the pause in `.konae/maintenance.json`. Pending notice deliveries can block transfer until the installation records their outcome. The Kernel serves a maintenance page, holds mail, calls and scheduled work, and refuses changes except `maintenance_set` and `project_import`.

## Consequences

The owner decides when to retire the origin. A live handoff protocol would require coordination between installations, a second manifest and domain transfer. Maintenance keeps the move possible even when the installations cannot contact each other. [Historical restore](0021-historical-copies-run-per-app-in-object-storage.md) recovers the same installation and applies different rules to keys and queued work.

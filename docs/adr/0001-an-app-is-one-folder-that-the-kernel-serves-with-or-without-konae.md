# One app folder runs with or without Konae

Status: accepted.

An owner can start an app in the editor, edit its files with Git and run it elsewhere. Separate project formats would force the owner to convert the app each time they switch tools.

## Decision

The Kernel is a Rust library and a standalone `kernel` binary that serves folders under `apps/<id>/`. The `konae` binary links the library and adds the editor, projects, owner accounts and owner MCP. The same Kernel enforces app rules in both binaries.

### Folder layout

| Path | Contents | What travels with an export |
| --- | --- | --- |
| `app/` and `konae.json` | Saved sources, visibility, signup and [module state](0015-an-app-turns-on-the-modules-it-uses.md). The editor and Kernel share path, count and size limits. | The saved draft, even when it differs from the publication. |
| `dist/` and optional `server/` | [Published artifacts](0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md) for pages and Functions. | The published build when present. Import into S3-protected storage also requires the published sources. |
| `data/` | Rows, accounts, Usage, secrets and the file index. The [file store](0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md) can keep bytes in a bucket. | Separate transfers for the business database including the Calls outbox, identity, files and Usage. Secrets stay in `data/secrets.sqlite` on the installation. |
| `.konae/` | Address claims, maintenance state and backups. | None. The destination supplies its own [address claims](0014-an-app-answers-on-its-hostname-a-custom-domain-or-a-path.md) and secrets. |

`konae init` writes the sources, settings, developer files and build scripts. A build creates the artifacts. The Kernel creates or opens the data stores. The editor uses saved project sources ahead of browser backups. A draft can change while the applied settings and artifact identity stay fixed for the [live release](0005-schema-sql-is-the-only-model-and-a-release-is-all-or-nothing.md).

### Owners and app users

Konae authorizes owners to manage projects. The Kernel authenticates app users against each app's own accounts. An app that needs administrators stores roles in its tables and checks the actor in SQL. Making an owner an administrator in every app would leave the previous owner in control after a move.

An owner can enter as an active user through a one-time link. Konae audits the entry and marks the session so Usage and Signals exclude it from that user's activity. Standalone `kernel` commands call the same operations locally. `kernel enter` records the machine login in the Kernel log. An admin page on the app's origin would expose owner controls to app scripts.

### Export and import

Local rehearsal and a move to another machine use the same export. A sleeping app can have SQLite images in the [installation cache](0018-s3-holds-the-confirmed-sqlite-history.md#idle-close-and-verified-reuse) and uploads in S3. Copying its directory can miss both. `project_export` opens the app under its locks and records the source and publication revisions, sizes and SHA-256 hashes. Downloading accounts and data requires [`export_data`](0002-browsers-reach-data-through-named-server-actions-and-owners-through-konae.md).

Accounts travel without sessions, email challenges, invitation tokens or entry links. Imported API keys retain their names, scopes and hashes with revocation reason `import`. Owner accounts, project records, credentials and installation mail jobs remain at the origin.

- For a new app, `release_plan` checks the `initialPackage` transfers, manifest, hashes, SQLite integrity, file ownership and free space. Konae assigns the project to the importing owner. A standalone Kernel can serve the complete folder directly.
- For an [existing app](../reference/export-and-import.md#import-into-an-existing-app), `project_import` replaces sources, data or both after a backup. `kernel import` replaces data only. Import checks the target schema, replaces rows as a set and keeps destination keys and sessions for active accounts. A public app that becomes private switches Open signup to Invitation only. S3-protected apps accept only data backups through `restore-backup`.

### Local work and cutover

`konae dev` uses local data so developers can work without production access. [`pull --data-only`](../cli.md#pull) stages a snapshot without changing the source baseline. `dev --reset` imports it after a backup. Schema confirmation during `rehearse` applies only to the snapshot. `publish` plans against live rows. `push` replaces published data after a backup and stops if an import is pending.

For a move, keep the origin in maintenance from the final export until the destination takes over. `maintenance_set` and `kernel maintenance` persist the pause in `.konae/maintenance.json`. The Kernel holds mail, calls and scheduled work and refuses changes except `maintenance_set` and `project_import`. Pending mail can block transfer until the installation records its outcome.

## Consequences

The owner can complete a move even when the installations cannot contact each other. Separating secrets from portable accounts keeps exports independent of row filtering. Restoring a [bucket point](0028-a-restore-point-names-what-the-bucket-already-holds.md) or an [independent copy](0021-historical-copies-run-per-app-in-object-storage.md) returns the same installation to an earlier state. Restore applies different rules to keys and queued work.

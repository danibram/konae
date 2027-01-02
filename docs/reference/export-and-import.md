# Export and import

Export the app folder to take one app's accounts, data and rules to another machine. Import it into a new app or over an existing one.

This page lists the tools, the parts of an export, the checks an import runs and every refusal word for word. It is for owners and agents who move an app. [Take the app elsewhere](../guides/take-the-app-elsewhere.md) walks through a move.

## Moving passkeys

The app folder carries the sign-in policy, account IDs, WebAuthn handles, public keys, credential IDs, relying party IDs and revocations in its settings and `data/identity.sqlite`. Private keys stay with the authenticator. Export removes sessions, links and pending challenges. A replacement import requires compatible accounts and keeps later passkey revocations and suspensions from the live app.

If you import a copy from before enrollment, the account disappears from the list. The app keeps the IDs of suspended accounts and revoked credentials. If a later import brings those accounts or credentials back, the restrictions still apply.

When replacing data, matching accounts keep their current password, email verification, passkeys and suspensions. An ID with a different email stops the import.

```mermaid
flowchart TB
  A{"Same passkey host?"} -->|Yes| B["Verify and select<br/>the original host"]
  B --> C["Use the existing passkey"]
  A -->|No| D{"Can the user sign in<br/>another way?"}
  D -->|Yes| E["Sign in and add<br/>a new passkey"]
  D -->|Passkeys only| F["Owner resets access<br/>for the same account ID"]
```

Verify the original hostname on the destination and select it for passkeys before signing in. If the hostname changes, the new host refuses both the old credentials and sessions from the previous host. Users with another sign-in method can sign in and add a new passkey. For a user who relies on passkeys alone, [reset access](../accounts-and-access.md#recover-a-lost-passkey) on the destination. This includes users who accepted an email invitation to a passkeys-only app.

Check that the person can open their original rows and files. Creating another account with the same name gives it a different ID. See [the recovery rules](../adr/0023-passkeys-for-private-apps.md#loss-and-recovery).

## Export and import an app

### Export

`project_export { projectId }` exports the published app and needs `export_data`. It hands over the app folder in two kinds of download:

- `folder`, one ustar archive with `konae.json`, saved `app/`, published `assets/` and `dist/`, and `server/` when the release has Functions.
- One download per part of `data/`.

The Kernel captures them under the app's locks, so no write lands halfway. Secrets, owners, agent credentials, sessions and `.konae/` never leave.

`sourcesAhead` compares `app/` with the release's `sourceDigest`. Older releases without a digest compare `app/actions.json` with the actions the release runs. [Revisions and drafts](#revisions-and-drafts) explains `publishedRevision` and `sourcesRevision`.

```json
{
  "manifest": {
    "format": "konae-package", "version": 1, "packageId": "…", "createdAt": 1762430000000,
    "deploymentId": "…", "projectId": "…", "visibility": "private",
    "signupPolicy": { "mode": "invitation", "allowlist": [] },
    "publishedRevision": 4, "artifactVersion": "v…", "sourcesRevision": 9,
    "contents": [
      { "name": "database", "size": 268435456, "sha256": "…" },
      { "name": "identity", "size": 110592, "sha256": "…" },
      { "name": "files", "size": 20987904, "sha256": "…" },
      { "name": "usage", "size": 61440, "sha256": "…" }
    ],
    "excluded": ["app sessions", "verification, recovery and invitation links", "…"]
  },
  "downloads": { "database": { "transferId": "…", "size": 268435456, "sha256": "…", "chunkBytes": 4194304, "expiresAt": 0 } },
  "folder": { "transferId": "…", "size": 40960, "sha256": "…", "chunkBytes": 4194304, "expiresAt": 0 },
  "sourcesAhead": false
}
```

| Component | What it is | Limit |
| --- | --- | --- |
| `database` | The app database, including pending Calls and portable notice intents, copied with `VACUUM INTO` | 256 MiB |
| `identity` | `identity.sqlite` without sessions, links or pending challenges, with every API key revoked at import | 64 MiB |
| `files` | A ustar archive with the Files index and the bytes referenced by registered modules | The destination's per-file limit and app-wide file quota |
| `usage` | `usage.sqlite`, present when the app recorded Usage or a Signal | 128 MiB |

Read each download with `transfer_read` until `nextOffset` equals `size`, check its SHA-256, and cancel it. The downloads expire after an hour and need `export_data`. The audit log records `project_export` for the export. For each component read, it records `package_download` when the requested offset is zero or the read is refused.

To move a live app, put the source in maintenance before the final export. Resume delivery on one installation only. Export refuses while a call attempt is in flight, or while a notice awaits a terminal result in the installation mail queue. Pending notice intents that the queue has yet to accept can resume after import. Before the final export, check that expected Intake Function effects have reached the app rows. The export carries the accepted bytes and outcomes but pauses pending Function attempts and marks their jobs failed. A pending direct Action can run on the destination. [Intake outcomes](../file-intake.md#how-a-version-is-accepted)

A package with pending notice intents requires the original app ID. If a pending intent already has a receipt, let the source finish handing off the intent to its mail queue before you export again.

### Import into a new app

These steps import an export into a new app on another installation. If the archive contains `assets/`, prepare a [static asset upload](../mcp-tools.md#publish-static-assets) for the destination project. Pass `assetsTransferId` alongside `transferId` to `release_plan`. Keep it separate from `initialPackage.components`, which carries the app's data.

1. **Create the project.** Call `project_create` on the destination with the same `projectId`.
2. **Set the signing secrets.** Set every signing secret with `secret_set`. An export leaves them behind.
3. **Upload each component.** Start each upload with `transfer_begin { size, sha256, projectId, component }`, so the upload may reach that component's limit.
4. **Plan the release.** Send the release payload that `release_plan` always takes, with `initialPackage`:

    ```json
    { "project": {}, "visibility": "private", "artifact": {},
      "initialPackage": { "manifest": {}, "components": { "database": "transferId", "identity": "transferId", "files": "transferId" } } }
    ```

5. **Apply the plan.** Call `release_apply`.

`release_plan` checks these before any Deployment exists:

- The manifest's format and version, and every component's limit.
- Each upload is complete, belongs to the caller and the project, was started for that component and matches the manifest's size and SHA-256.
- Every SQLite file passes `integrity_check`, and the accounts file has `app_users`.
- Every file has its bytes at the indexed size, within the quotas, and every file owner is an account in the export.
- The volume has room for the components, a copy of the database for the schema check and 64 MiB to spare.
- The release's `schema.sql` and actions run against the imported database.

`release_apply` copies each component into the new app folder's `data/` and checks its SHA-256. It deletes sessions, links and pending challenges, revokes live API keys and unpacks the files.

- Pending invitations arrive without their links, so each needs `app_invitation_resend` on the destination.
- A failed apply can be retried with a new plan. Repeating an applied plan returns its receipt.
- The Signup Policy comes from the manifest unless the payload sets `initialSignupPolicy`. When neither names one, a public app gets Open and a private app gets Invitation only.

[The walkthrough](../mcp-walkthrough.md#14-import-on-a-second-kernel) shows the calls.

### Refusals

| Refusal | Message |
| --- | --- |
| Export without `export_data` | `Unknown tool or insufficient permission. project_export needs a credential with export_data. Run konae login --browser --export-data --url <installation URL> --dir <folder>, or use a token from token_create that includes it.` |
| Reading an export's download without `export_data` | `Permission denied for export_data.` |
| `initialPackage` for a project that has a Deployment | `Portable state can only be imported on the first deployment.` |
| Upload bytes that differ from the declared SHA-256 | `Upload size or SHA-256 mismatch.` |
| An upload that differs from the manifest | `The database component does not match the size and SHA-256 in the manifest.` |
| Another manifest version | `Package version 2 is not supported. This Kernel reads version 1.` |
| A file whose ID the bucket already holds with other contents, on an installation with [restore points](../operate.md#restore-points-in-the-bucket) | `App <app> already stored other contents as file <id>, and its restore points need them. Give the new contents a file ID of their own.` |
| A custom domain another Deployment on the destination serves | `Package import failed: <name> already serves another Deployment on this installation. …` |
| A component over its limit | `Transfer size is outside the limit of 67108864 bytes for the identity component.` |
| Not enough disk at `transfer_begin`, `project_export` or `release_plan` | `Not enough free space on the Kernel volume to import this app: 340 MiB needed, 120 MiB free.` |
| A database that holds a trigger or a view | `The database holds CREATE TRIGGER <name>, and Konae runs no triggers or views. Drop it before importing.` |
| An accounts or usage component that holds a trigger or a view | `The accounts component holds CREATE TRIGGER <name>, and Konae runs no triggers or views. Drop it before importing.` |
| An accounts component with a password hash this Kernel did not write | `The accounts component holds a password hash this Kernel did not write.` |

### Import into an existing app

`project_import` replaces a published app with an exported folder and needs `publish`. Every request needs `projectId` and `replace`. `transferId` is the completed upload of the release JSON, which describes the project and artifact and may carry the source files and artifact itself. `sourcesTransferId` and `artifactTransferId` are optional uploads for those parts when they travel separately.

| `replace` | Requires | Optional | What it does |
| --- | --- | --- | --- |
| `sources` | `transferId` | `sourcesTransferId` for files under `app/`, `artifactTransferId` for `dist/`, `assetsTransferId` for `assets/` | Publishes those inputs and makes the source files the editor opens |
| `data` | `package { manifest, components }`, uploaded as for a new app | | Replaces the database, the accounts, the files and Usage. The database takes the live schema |
| `both` | `transferId` and the data package | `sourcesTransferId`, `artifactTransferId` and `assetsTransferId` | Both of the above. The database takes the release's schema |

[Static assets](../mcp-tools.md#publish-static-assets) travel with the sources. Omit `assetsTransferId` to preserve the published files. A data-only import keeps those files and rejects an asset upload. The `files` package component holds app user uploads.

It never merges rows. It first writes a backup of what it replaces. `database_execute` operation `list-backups` lists that backup as `Before import`, with `holds` naming `data`, `sources` or both, and `restore-backup` brings it back. For an app with S3 storage protection, `restore-backup` accepts data backups. It refuses backups that include sources.

The app keeps its sign-in methods, addresses, secrets and existing API keys. Sessions remain for accounts that are still active. The app keeps its Signup Policy unless the release takes a public app private, in which case an Open policy becomes Invitation only. A private app [stays private](./accounts.md#visibility), even when the folder says public.

A schema change that loses data answers `{ imported: false, replace, schema }` and changes nothing. Once the owner agrees, call again with `schema.confirmation` as `confirmSchema`. Otherwise the answer is `{ imported: true, replace, backup, schema }`.

An import of `sources` or `both` also returns `deployment`. For an app that offers passkeys, `data` and `both` add `passkeyNotice`. It names the address where passkeys work and says how people can sign in if the hostname changed. The editor shows it after the import. See [Moving passkeys](#moving-passkeys).

`project_import` works while the app is in maintenance. In the editor, **Settings > Move the app** has an Import section that reads the `.tar` that Export downloads.

## Export and pull with the CLI

`konae export --dir <folder> --out <empty folder> --with-data` downloads the saved sources, published artifacts and app data. The CLI writes the published `dist/` and Function bundles as exported. A later `konae dev` builds from the saved sources, which can include unpublished edits.

`konae pull` stages the saved sources, published artifacts, settings, and data in `.konae/pull/`. It records the observed source revision and digest for that installation and project.

- A clean pull installs incoming `app/`, `assets/` and `konae.json`. It leaves `dist/` staged under `.konae/pull/dist/` and does not replace the local build.
- If local source, asset or settings digests differ, pull preserves them and stages the incoming `app/`, `assets/`, `dist/` and `konae.json`.

The exported `app/` can contain draft sources ahead of the release. When the draft differs, importing the published snapshot into S3-protected storage also requires the published sources. `konae.json` carries the applied rules in its `released` snapshot (`konae.json.released`).

### Accept staged sources

First preserve local work outside the app folder, including `app/`, `assets/` and `konae.json`. From the app folder, back them up to a new sibling directory, copy the staged files in and pull again:

```sh
mkdir ../my-app-before-pull
mv app ../my-app-before-pull/app
if [ -d assets ]; then mv assets ../my-app-before-pull/assets; fi
cp konae.json ../my-app-before-pull/konae.json
cp -R .konae/pull/app ./app
if [ -d .konae/pull/assets ]; then cp -R .konae/pull/assets ./assets; fi
cp .konae/pull/konae.json ./konae.json
konae pull --dir .
```

Keep the backup until you have checked the incoming files. The second pull records the observed source revision. To carry local edits forward, merge them from the backup and run `konae publish`.

These steps resolve the source revision conflict. They do not import the staged data. Run `konae dev --reset` to back up local `data/` and import the pulled data. `konae push` refuses while that data import is pending, and becomes available after `dev --reset` records the imported package.

On a `kernel` binary without Konae, `kernel import <folder>` replaces the app's data after a backup.

## Revisions and drafts

- `publishedRevision` records the Project publication revision that the package carries.
- `sourcesRevision` advances when Konae accepts sources through project creation, source saves, release, source import or source-backup restore.
- `konae.json` and `app/` in an export can carry a draft ahead of the release.
- The `released` snapshot in `konae.json` (`konae.json.released`) and the Kernel's Installed record retain the effective released settings, actions, schema and artifact identity.
- On restart, an unchanged `dist/` keeps that applied snapshot. A changed artifact applies the current sources and matching settings through the normal schema confirmation path.
- A legacy folder recovers its applied state from its Installed record and live database. It never treats a saved draft as released.

## For people who change Konae

`McpClient.upload(bytes, projectId, component)` in `src/mcp/client.ts` makes the three calls of one component upload, starting with `transfer_begin`.

## Read next

- [Take the app elsewhere](../guides/take-the-app-elsewhere.md)
- [Invite people](../guides/invite-people.md)
- [The CLI](../cli.md#pull)
- [The walkthrough](../mcp-walkthrough.md#14-import-on-a-second-kernel)

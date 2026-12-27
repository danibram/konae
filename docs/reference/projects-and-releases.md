# Projects and releases

This page states the owner tools that create a project, publish it, set its contact email, put it in maintenance and move its bytes.

A project holds an app's sources. A release publishes them as the Deployment, and the Action Contract describes its actions.

| Tool | Needs | Read-back | Section |
| --- | --- | --- | --- |
| `project_create` | `write` | `project_inspect` | [Projects](#projects) |
| `project_sources_save` | `write` | `project_sources_read` | [Projects](#projects) |
| `project_delete` | `write` | `projects_list` | [Projects](#projects) |
| `project_build`, `project_build_cancel` | `write` or `publish` | `project_build_read` | [Build and publish](#build-and-publish) |
| `project_build_read`, `project_build_review` | `read`, `write` or `publish` | Build events or a review URL | [Build and publish](#build-and-publish) |
| `project_dependencies_edit` | `write` | `project_build_read` | [Propose a dependency edit](#propose-a-dependency-edit) |
| `release_plan` | `publish` | Its answer is the plan | [Build and publish](#build-and-publish) |
| `release_apply` | `publish` | `release_read` | [Build and publish](#build-and-publish) |
| `release_read` | `read` | Its answer is the stored receipt | [Build and publish](#build-and-publish) |
| `contact_email_set` | `publish` | `contact_email_read` | [Contact email](#contact-email) |
| `maintenance_set` | `publish` | `maintenance_read` | [Maintenance](#maintenance) |
| `transfer_begin`, `transfer_write`, `transfer_complete` | `write` or `publish` | `transfer_status` | [Transfers](#transfers) |

Owner tools use `projectId` for the app identifier.

## Projects

### Create a project

`project_create { name, projectId?, slug?, manifest?, template?, designSystem?, accent?, sourcesTransferId? }` needs `write`. It registers a project and returns a template's files. They are the files `konae init` writes, because both read the same template list.

Read `platform_guide` with `{"topic":"design"}` for component markup and design choices. For example, `project_create` with `{"name":"Bookings","template":"form","designSystem":"linear","accent":"#146c60"}` returns the styled template. Choose `neutral` (default), `linear` or `pasaje`. The optional accent takes six hex digits after a hash. When supplying `sourcesTransferId`, put the design directly in the uploaded stylesheet and omit both design arguments.

The template is `tasks`, `notes` (the default), `members`, `form`, `webhook`, `digest` or `gallery`. Without a `manifest` the project takes the template's visibility.

`project_inspect` returns the project, its Deployment and `sourcesRevision`. Set `includeAssets: true` for the [published asset paths and checksums](../mcp-tools.md#publish-static-assets). The revision advances when Konae accepts source changes through project creation, source saves, releases, imports or a source backup restore.

The editor uploads a new app's sources without a `projectId`, then calls `project_create` with `sourcesTransferId`. Konae checks the files and saves the project and its sources in one transaction, answering `sourcesRevision: 1`. A failed upload leaves no project. Repeating the same files returns the saved revision. Other files cannot replace a save through `project_create`.

### Save sources

`project_sources_save { projectId, transferId, expectedRevision }` saves when `expectedRevision` matches the current `sourcesRevision`. The owner MCP requires a completed upload bound to the same project.

The upload can be a full source document with `id`, `name`, `slug`, `files`, `directories`, `manifest` and `updatedAt`. `encodings` is optional. UTF-8 file contents are strings. Binary contents are base64 strings named by `encodings: { "path": "base64" }`.

An app folder stores the decoded bytes under `app/`. Its optional `konae.json` field `sourceEncodings` maps paths relative to `app/` to `"base64"`. A declared file reads back as base64 even when its bytes form valid UTF-8 or the file is empty. For other paths, Konae reads valid UTF-8 as text and returns other bytes as base64. A source save that replaces a binary file with text or deletes it removes that path from the map.

```json
{ "id": "app_notes", "name": "Notes", "slug": "notes", "updatedAt": 1762430000000,
  "files": { "index.html": "<main id=app></main>", "app.js": "...", "schema.sql": "...", "actions.json": "..." },
  "directories": [],
  "manifest": { "version": 1, "visibility": "private" } }
```

A save without one of these parts is refused with the part and its shape.

The editor applies shared path, count and decoded-size checks before upload. It sends a full document when needed, or a delta against the saved revision:

```json
{
  "format": "delta",
  "metadata": {
    "name": "Notes",
    "slug": "notes",
    "directories": [],
    "manifest": { "version": 1, "visibility": "private" },
    "updatedAt": 1762430000001
  },
  "files": { "styles.css": "body { color: #222; }" },
  "removedPaths": []
}
```

A delta replaces the named files and removes `removedPaths`. It replaces metadata with the fields under `metadata`. For binary changes, add an `encodings` object for those changed paths. The save answers `{ "revision": 2 }`.

In one measured case, opening a project transferred a 705,659-byte document, while changing one CSS file sent a 544-byte delta. Project cards read metadata without downloading sources. Opening a project loads that project's files.

The editor cancels known transfers after success, errors, replacement or navigation. When the editor leaves a project while it still reads the full source document, it sends a keepalive cancellation keyed by request ID. If the browser stops before sending it and the transfer ID was never received, the owner transfer remains until its one-hour expiry.

New projects save their files under `app/`. The Kernel does not require `sources.json` or `manifest.runtime` to open an app folder. A publish from a folder updates the same sources the editor opens.

### Delete a project

`project_delete { projectId, name }` needs `write`. `name` must equal the project's name, or the call answers `The name does not match this project. Type the project's name exactly to delete it.`

Deleting removes access. The project leaves the owner's list, its scheduled work stops, and its hostname, path address and custom domain stop answering at once and can be used by another app. No tool, credential or app account can open it again.

The installation keeps the stored rows, app accounts, uploaded files, sources and signing secrets, and records the project, its owner and the time in `installation_deleted_projects`. With installation storage they stay in the bucket. Otherwise the app folder moves to `deleted/` in the data directory, and so does the folder of a project that never published. Uploads that live in an S3 file store stay there. Copies made after the deletion do not include the project. No command brings a deleted project back, and its ID cannot be used again.

To erase a person's data, delete their rows, account and files before you delete the project. Earlier versions can survive in [restore points](../operate.md#restore-points-in-the-bucket) and independent copies. Their removal depends on retention and cleanup. Disabling the sweep keeps old objects in layout 2. Layout 1 has no sweep.

It answers with the deleted Deployment IDs. Read back with `projects_list`.

It also works on an app in maintenance. Export the app first if you may want it back. The build agent does not get this tool.

## Build and publish

With managed builds enabled, the editor, CLI and agent compile the candidate on the installation and publish by reference.

1. Call `project_build` with the project, the observed source revision, the candidate digest and a request ID. Use the saved sources or pass a transfer of the complete candidate. The CLI starts this step with `konae build --remote`.
2. Read `project_build_read` by build ID. Pass the last `nextCursor` as `after` until the cursor reaches the terminal result's `lastSeq`. `project_build_cancel` requests cancellation. Read the terminal on the same build ID.
3. Use `project_build_review` with `projectId`, `buildRef`, `candidateDigest` and `reviewedArtifactDigest` to open the page and Functions on the review origin.
4. Pass those same fields and `observedSourcesRevision` to `release_plan`. After the owner confirms the plan, call `release_apply`, then recover the receipt with `release_read` and observe the Deployment with `project_inspect`.

The review Kernel generates temporary credentials for signed routes and authenticated Calls. Planning and applying the release check the credentials configured on the destination installation.

When replacing [static assets](../mcp-tools.md#publish-static-assets), pass `assetsTransferId` to `project_build` with a `publish` grant. The review serves those files. If you change them, build and review again. A release with no upload keeps the published assets.

The managed result fixes both artifact trees. If sources, settings or permissions change, plan and apply check whether the reviewed candidate still matches. Imports and restores continue to validate the artifacts in their app folders.

### Propose a dependency edit

Call `project_dependencies_edit` with `projectId`, `baseRevision`, `root`, `package`, an exact npm `version` and a `requestId`. Set `root` to `app` or `app/build`. The job prepares the proposed package manifest and lockfile.

Read the proposal with `project_build_read` and `dependencyDiff: true`. To accept the files, include them in a source save at the same revision and read back the saved revision with `project_sources_read`.

### Client artifact publishing

When managed builds are disabled, the CLI builds the folder and publishes it with two commands. The editor's Publish follows the same release steps.

```sh
bun run konae -- build --dir /tmp/my-app
bun run konae -- publish --dir /tmp/my-app
```

```mermaid
sequenceDiagram
  participant C as Editor or CLI
  participant M as Owner's MCP
  participant K as Kernel
  C->>M: Upload files
  C->>M: release_plan
  M->>K: Check schema
  K-->>M: Changes
  M-->>C: Plan and losses
  C->>M: release_apply
  M->>K: Apply plan
  C->>M: release_read
  M-->>C: Receipt and URL
```

The editor or CLI builds `dist/` from `app/` and uploads sources and artifacts separately. For each upload, use `transfer_begin`, `transfer_write` and `transfer_complete`. Pass both transfer IDs and the observed source revision to `release_plan`.

Review the proposed schema changes before calling `release_apply` with the plan ID. If the change loses data, ask the owner to confirm each loss before sending `confirmSchema`. See [CLI publish options](../cli.md#publish) or the `publishing` topic of `platform_guide`.

Use `release_read { projectId, planId }` with a current `read` grant for that project. The tool returns the stored receipt and the source revision the plan confirmed. An unconfirmed plan returns `receipt: null`. Reading either result changes nothing and uses no transfers.

The CLI and editor send the source revision they observed. `release_plan` and `release_apply` both refuse if the sources changed, including a save made after planning. A stale refusal names `sources.revision-conflict`. Pull before publishing again.

A successful release advances the revision and stores `app/`, `dist/` and any [static assets](../cli.md#publish-static-assets) together. Repeating an applied plan returns its receipt. A republish keeps the address and the database, and stops serving files the new artifact lacks.

### Source and artifact uploads

The source upload carries every file of `app/`, with binary files encoded as base64. Konae checks the source paths and leaves out dot entries and `node_modules`.

| Upload | Limit |
| --- | --- |
| Decoded sources | 20 MiB across at most 1000 files, with paths up to 240 bytes |
| Serialized source upload | 32 MiB |
| Build Artifact | 16 MiB decoded and 1000 files |
| Static assets in `assets/` | 256 MiB across 50,000 files, plus a 24 MiB index |

The editor and CLI apply the same source path, file-count and decoded-size rules. Source files may be binary, and base64 encodings keep their bytes.

### Content Security Policy

A published app runs under the Kernel's Content Security Policy ([the architecture](../architecture.md#isolation-of-hosted-code)). The inline scripts of each HTML page run because the Kernel allows each by its hash. Inline event handler attributes, scripts from other origins and requests to other origins do not run.

### Signup Policy on the first release

`signupPolicy` in `konae.json` names who may create an app account on the first release. `init` writes it beside the module state, and private templates turn auth on. A new app with no policy starts with Invitation only. An imported package with no policy keeps the earlier default, which is Open for a public app.

Later releases keep the installed policy. The CLI warns when the folder's policy differs, then publishes without changing it. Change the policy in the editor's **Settings > Access > Users**, or call `module_set` on auth with a credential that holds `manage_users`.

### The schema change

`release_plan` loads `schema.sql` into a scratch database, compares tables, columns and indexes with a copy of the live database, and answers the schema change under `schema`:

```json
{ "statements": ["DROP TABLE \"notes\""],
  "losses": [{ "table": "notes", "column": null, "sentence": "Drops table notes and its 2 rows." }],
  "confirmation": "<64 hex characters>" }
```

| Change | What happens |
| --- | --- |
| A new table, column or index | Applies and keeps every row. `losses` is empty and `confirmation` null |
| A dropped table, a dropped column or a changed column type | Fills `losses`. `release_apply` runs it only with `confirmSchema` set to that `confirmation` |
| A renamed column | Counts as a dropped column and a new one |

Without `confirmSchema`, or with another plan's, `release_apply` refuses with `schema.confirmation-required` and changes nothing. The editor shows the losses before it publishes, and `publish` and `dev` print them and ask.

Where SQLite cannot change a table in place, the Kernel rebuilds it in one transaction. It copies every column that still exists and checks that no row breaks a foreign key. A copy that a new constraint refuses stops the release, such as a NOT NULL column without a default on a table with rows.

`schema.sql` may only create tables and indexes and must be safe to run twice. A CHECK constraint, an expression or partial index and a generated column may call SQL functions except `load_extension`, `readfile`, `writefile`, `edit` and `fts3_tokenizer`. Applying it caps each value at 2 MiB and the whole schema at 30 seconds.

### What the build publishes

`konae build`, the editor's Publish and an app folder's `npm run build` use one shared builder. Exact dependency versions and build rules match. Package resolution differs. The editor uses esm.sh and a local build uses `node_modules`, so the bundles are not byte-identical.

**npm packages.** A page imports an npm package by name once `package.json` lists it under `dependencies` with an exact version, such as `"preact": "10.24.3"`. The editor's build fetches it from esm.sh. `konae build` and `npm run build` read it from `node_modules`, so run `npm install` first. The package goes into the bundle, and the published app loads nothing from another origin. A version range, a `node:` module or a bare import the list lacks fails the build with a sentence that names the fix.

**Pages.** A page is every `.html` file at the Capsule root and under `pages/`. `pages/guide/install.html` answers at `/guide/install.html` and `/guide/install`.

**Public files.** Every file under `public/` is served as it is, without the prefix. `public/robots.txt` answers at `/robots.txt`.

**Other files.** Any other Capsule file ships only when a page, or a stylesheet a page loads, names it. The build follows:

- `<script src>`;
- `<link href>` with rel `stylesheet`, `icon`, `apple-touch-icon`, `mask-icon`, `manifest`, `preload`, `modulepreload` or `prefetch`;
- `src`, `srcset` and `poster` on media elements;
- `url()` and `@import` in CSS.

The build does not follow links, other origins, `data:` URLs or paths under `/_konae`. `schema.sql`, `actions.json` and every file no page names stay out.

**Fragments and whole documents.** A page with no doctype and no `<html>` is a fragment. The build puts it in the Capsule document with `styles.css`, the app bundled from `src/main.ts` or `app.js`, and the SDK. A page that is a whole document keeps its own head, and the build loads `/runtime.js` first in it. A `<script type="module" src>` is bundled with its imports.

A fragment page names its title and icon by opening with a `<title>` and any icon `<link>`. The build moves them into the head. A Capsule without `index.html` gets the fragment `<main id=app></main>`.

| Refusal | When |
| --- | --- |
| `about.html references /team.jpg, but the Capsule holds no team.jpg.` | A page or stylesheet names a file the Capsule lacks |
| `guide/a.html references ../../x.js, which leaves the Capsule.` | A reference climbs above the Capsule root |
| `about.html and pages/about.html would both publish at /about.html. Keep one.` | Two files land on one path |
| `public/_konae/x.txt would publish at /_konae/x.txt, under /_konae, which the Kernel keeps.` | A file lands under `/_konae`, `/oauth`, `/.well-known` or `/mcp` |
| `The Capsule holds runtime.js, the name the build gives the Konae SDK. Rename it.` | The Capsule has its own `runtime.js` |
| `index.html loads /src/main.ts as a module. A page loads JavaScript, so name a .js or .mjs file and let the build compile it.` | A module script names a file that is not `.js` or `.mjs` |
| `app.js imports CSS. Link the stylesheet from the page instead.` | A document page's module imports a stylesheet |
| `Routing must be "pages" or "spa".` | `routing` has another value. `release_plan` refuses it with the same words |

### How the Kernel answers a path

`manifest.routing` in `konae.json` chooses how the Kernel answers a path the artifact does not hold. It is `"pages"` when absent. Use `"spa"` for an app that routes in the browser.

| Request | `"pages"` | `"spa"` |
| --- | --- | --- |
| A file the artifact holds | The file with its content type | The same |
| `/about`, with no extension | `about.html` when the artifact holds it | `index.html` |
| `/guide/` | `guide/index.html` when the artifact holds it | `index.html` |
| Anything else | 404 with the artifact's `404.html`, or a small Kernel page | `index.html` with 200 |
| A path under `/_konae` | Never an app file | Never an app file |

An HTTP route wins over an artifact file at its path for its method.

A file the Kernel does not know the type of is `application/octet-stream`. Every file carries `X-Content-Type-Options: nosniff`. Every HTML page gets the Content Security Policy with the hashes of its own inline scripts.

A file sent with 200 carries `Cache-Control: public, no-cache` on a public Deployment and `private, no-cache` on a private one. It carries an `ETag` of the artifact version, so the Kernel answers 304 until the next publish.

The artifact limit counts the bytes stored after base64 is decoded.

## Action Contract

```sh
bun run konae -- contract --dir /tmp/my-app
bun run konae -- conform --url http://my-app.localhost:8796 --contract /tmp/my-app/action-contract.json --token <app session token>
```

`contract` reads `app/actions.json` and `app/schema.sql`. It writes `action-contract.json`, its JSON Schema, `action-contract.md` and `actions.d.ts` beside `konae.json`, or into `--out`. `dev` writes `actions.d.ts` on every start and change. The editor shows `action-contract.md` in Files, read-only.

`actions.d.ts` types `miniapp.actions.call` by action name, input and returned columns. It leaves out actions a page cannot call: scheduled mutations, `then` mutations and actions whose route is their only door.

For each Server Action the contract states:

| Field | What it holds |
| --- | --- |
| `kind`, `access`, `actorBound` | The kind, the access, and whether a binding passes the caller's ID |
| `inputs` | Each input with its type, whether it is required or nullable, and a string's `maxLength` |
| `output` | The columns a query returns with their SQLite affinity, nullability and source column, or `changes` for a mutation |
| `signal` | The Signal's name and the input keys in its properties |
| `guard` | The refusal it answers when its statement changes no row |
| `runtime` | The endpoint, `/_konae/mcp`, the `actions_invoke` tool and the callers it accepts |
| `http` | The route's method, path, input reading, signature, callers and `onlyDoor` |
| `errors` | The exact messages the Kernel answers for this action, and the HTTP status on a route |
| `limits` | The top-level `LIMIT`, the 1000-row and 2 MiB cap, the 2-second deadline, the rate limits and a route's 64 KiB body |
| `statement`, `bindings` | The SQL and its binding order, so the contract converts back to the same `actions.json` |

An expression column without `AS`, such as `count(*)`, is listed under `unnamed`, and `contract` and the Gate warn about it. Types come from `schema.sql`, which SQLite does not enforce.

### Conform

`conform` is what a replacement backend runs. It runs every mutation once, so point it at a test Deployment. It exits with 1 when any check fails.

1. It calls every action through the runtime endpoint with generated inputs and checks the answer's shape.
2. It probes each refusal the contract lists: undeclared actions and inputs, missing, mistyped, empty or overlong inputs, callers without a session, and on a route every signature, key and body refusal.
3. A guarded mutation must answer its guard when its statement changes no row.

A refusal passes only when the contract lists the message and the backend answers with it.

| Option | What it gives `conform` |
| --- | --- |
| `--token` | An app session token. Without it, `KONAE_APP_EMAIL` and `KONAE_APP_PASSWORD` sign in for one |
| `--secret <name>=<value>` | A secret that signs a route. It may repeat |
| `--key` | An API key to send |
| `--inputs <file>` | Real inputs keyed by action name, such as `{ "items.jsonin": { "ids": "[1, 2]" } }`, for a statement that reads a string as more than text |

`conform` reports a check that needs a credential it was not given as skipped.

## Contact email

`"notify": { "to": "owner" }` sends to the app's contact email, `contactEmail` in `konae.json`. An export carries it, and a `kernel` binary sends there too.

A first publish from Konae takes the folder's address. When the folder names none, Konae fills in the owner's email if it knows it. An owner who signs in through Clerk has none in Konae and sets it. Later publishes keep the Deployment's address and warn when the folder names another one.

`contact_email_set { projectId, email }` sets it, or clears it with `email: null`, and needs `publish`. **Settings > General** in the editor has the same field.

`contact_email_read { projectId }` answers `{ deploymentId, contactEmail, ownerNotices }`, where `ownerNotices` names the actions that send to it. With `contactEmail` null and `ownerNotices` listed, those notices are not sent. Usage counts each as `owner-has-no-email`.

## Maintenance

An app in maintenance takes no writes. Put an app in maintenance before you export it to move it, so no write is lost.

Its host answers a page request, or any `GET` outside `/_konae/`, with a 503 maintenance page. It answers every other request with 503, `Retry-After: 300` and:

```json
{ "error": "This app is in maintenance. It accepts no writes, signups, recovery, administrative changes or email until it comes out of maintenance.", "maintenance": true }
```

That covers actions, uploads, file reads, signup, sign-in, recovery, invitations, HTTP routes and the runtime endpoint. The app's email, calls and schedules wait.

Owner tools that would change the app answer with the same message. These keep working:

- tools ending in `_list` or `_read`;
- `project_export`, `release_plan` and `project_import`;
- `database_execute` with `inspect`, `browse` or `list-backups`;
- `maintenance_set`.

`maintenance_set { projectId, on }` needs `publish`. **Settings > General** in the editor has the same switch.

`maintenance_read { projectId }` answers `{ maintenance, since, unreadable, installation }`. `installation` names a hold on the whole installation after a restore. Taking the app out of maintenance does not lift that hold.

The state is `apps/<id>/.konae/maintenance.json`, which a restart and a copy keep.

An owner moves an app with no lost write in three steps:

1. Put it in maintenance.
2. Export it.
3. Import the folder on the other installation.

### Changes a restore cannot undo

`app_user_suspend`, `api_keys_revoke` and `konae owner-account-suspend` write each change to every copy target before they answer. So a restore cannot bring back what was revoked.

When a target cannot be written, the tool answers `The change holds on this server, but it could not be recorded at the copy target, so a restore could undo it …`. Repeating the request records it. [Operate an installation](../operate.md#data-directory-and-copies) covers copies and restore.

## Transfers

A transfer moves bytes to or from Konae in blocks. [The limits page](../limits.md#sources-transfers-and-publishing) lists how many a caller holds, how long they last and how large they may be.

1. **Begin.** `transfer_begin` declares the size and SHA-256. It answers `chunkBytes`, 4 MiB on the owner's `/mcp` and 64 KiB on an app's runtime endpoint.
2. **Write.** `transfer_write` sends blocks of at most `chunkBytes`, in base64. Follow that number, not a constant. A smaller block is accepted. Each write answers `nextOffset`, so a 5 MB release is two writes and needs no `transfer_status` between them.
3. **Complete.** `transfer_complete` checks the size and hash and freezes the bytes.

`transfer_read` answers blocks of `chunkBytes` too.

The server accepts an identical retry at the same offset and refuses different content. `transfer_status` lets a client resume from the last offset.

Cancel transfers you no longer need. `transfer_status` then answers `Transfer not found or expired.`, which confirms the cancel.

### Upload a whole file from a page

On an app's host, a signed-in app user may instead send the whole file as the body of `PUT /_konae/transfers/<transferId>`, with the page's own origin and session cookie. `miniapp.files.upload` uses it.

For a temporary transfer, the Kernel writes from byte 0, computes the SHA-256 as it receives bytes, and holds the transfer lock through completion. It checks the size and digest against the declaration, then answers `{ "result": { "transferId", "complete": true, "sha256" } }`. A size or digest mismatch returns 400 and leaves the transfer open for a retry. If the response is lost, check `transfer_status` before sending the body again.

### Audit log

The audit log in Konae's `konae.sqlite` records each owner tool call with its project or Deployment. It never records an email, a token or a secret's value.

An export download or a component upload writes one row at its first block, not one per chunk. The log keeps the newest 10,000 rows per owner and drops rows older than 30 days.

For app users the Kernel records only an upload that stores a new file and a delete that removes one.

## For people who change Konae

- `project_create` and `konae init` read the same templates, `kernel-rs/konae/src/project-templates.json`.
- The shared builder is `src/lib/static-artifact.js`.

## Read next

- [Make your first app from the editor](../guides/first-app-from-the-editor.md)
- [Edit the app's files with the CLI](../guides/edit-files-with-the-cli.md)
- [Take the app elsewhere](../guides/take-the-app-elsewhere.md)
- [The CLI](../cli.md)
- [Limits](../limits.md)

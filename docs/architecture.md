# Konae architecture

This page shows how Konae and the Kernel fit together, where each app's state lives, and how the Kernel keeps apps apart. It is for people who change Konae.

Use [the domain map](#domain-map) to find the code and tests for a product change. [One installation](#one-installation) shows how the processes fit together. [Who owns which store](#who-owns-which-store) shows where state lives.

## Domain map

The [product vocabulary](../CONTEXT.md) names the concepts. Start in the module that can decide whether a change is valid and confirm it. The editor, CLI, HTTP and MCP carry requests to those modules.

| Product work | Start here | Check the result here |
| --- | --- | --- |
| Describe and edit an app | `src/agent/apply.ts` merges a validated proposal. `src/EditorApp.tsx` coordinates the workbench, `src/runtime/` runs the preview, and `kernel-rs/konae/src/conversations/` owns saved conversation history and execution leases. | `src/agent/apply.test.ts`, `tests/durable-mvp/` |
| Validate app rules | `src/agent/gate.ts` checks the Capsule. `kernel-rs/kernel/src/actions/` and `deployments/validation.rs` check what will run. The two sides use the shared case files in `kernel-rs/kernel/src/`. | [Gate and Kernel](./gate-and-kernel.md#how-the-two-doors-stay-the-same) |
| Save sources and publish | `kernel-rs/konae/src/projects/` works with saved sources and release plans. `projects/catalog.rs` confirms Project revisions and receipts. `kernel-rs/kernel/src/deployments/` confirms and activates the live Deployment. `src/deployments/release.ts` drives the same owner tools from the CLI and editor. | `src/deployments/release.test.ts`, `tests/mcp.integration.test.ts` |
| Decide who can act | `kernel-rs/konae/src/owners/` owns installation accounts and OAuth. `kernel-rs/konae/src/mcp/mod.rs::owned_project` checks delegated scope and Project ownership. `kernel-rs/kernel/src/app_accounts/` owns app accounts and sessions. `actions/` and `files/` use the app actor to apply row and file rules. | [Accounts and access](./accounts-and-access.md), `tests/kernel-export.integration.test.ts` |
| Run a published app | `kernel-rs/kernel/src/routing/` resolves addresses and serves pages. `actions/`, `functions/`, and the other [Kernel modules](#modules-of-kernel) own their declarations and effects. | `tests/page-paths.integration.test.ts`, `tests/static-publishing.integration.test.ts` |
| Take an app with its data and rules | `kernel-rs/kernel/src/app_folders/` owns the portable format, startup, and replacement. `app_data/` owns schema changes and database backups. Start an editor export at `src/lib/export-project.ts`, a CLI export at `scripts/konae.ts::exportLocal`, or an archive import at `src/lib/import-folder.ts`. | `tests/package.integration.test.ts`, `tests/kernel-export.integration.test.ts` |
| Operate or recover an installation | `kernel-rs/kernel/src/installation/` owns installation stores. `app_recovery/` confirms and recovers protected app state. `copies.rs` and `copies/` copy and restore the whole installation. `kernel-rs/backup/` implements the storage format. | [Recovery drill](./recovery-drill.md), `tests/copy-restore.integration.test.ts` |

Keep a capability's declarations, decisions, and state together. For example, Files decides which app actor may read a file. File Store retrieves the bytes, and the HTTP or MCP adapter returns them. When moving a decision, follow its callers and the code that confirms it. Put tests for the decision with its owner and keep tests that cross owners at the product entry point.

### Tests, examples and experiments

- Tests next to a module cover its rules. `tests/` drives Konae, the Kernel and the editor across module boundaries. CLI tests also live beside `scripts/konae.ts`. Root `package.json`, the Cargo manifests and `.github/workflows/` list the commands that run them.
- `examples/product-fit/` holds apps that exercise the product. `examples/site/` and `examples/architecture-map/` are Konae apps. Edit the documentation in `docs/` and generate the site with `bun run docs:site`.
- `spikes/` and the research notes under `docs/architecture/` record experiments and measurements. Follow the [architecture decisions](./adr/README.md) and the implementation for the current contract. Keep benchmarks with the work they measure and record the workload, environment, and result.

## One installation

```mermaid
flowchart TB
  OWN["Owners<br/>in the editor, the konae CLI<br/>or an agent's MCP client"]
  RUN["Visitors, app users<br/>and other services"]
  subgraph process["Main process, the konae binary"]
    KO["Konae<br/>owner's MCP on /mcp, OAuth,<br/>owner accounts, project list"]
    KE["Kernel<br/>Server Actions, functions, app accounts, files,<br/>schedules, notices, routes, calls, Usage"]
    FX["functions-executor crate<br/>Rust supervisor and IPC"]
  end
  subgraph child["On-demand child process"]
    RUNNER["Functions runner<br/>StarlingMonkey or deno_core"]
  end
  OWN -->|"the editor host"| KO
  RUN -->|"each app's own host"| KE
  KO -->|"calls the library"| KE
  KE -->|"supervisor API"| FX
  FX -->|"spawn, then bounded IPC/7"| RUNNER
  subgraph data["One data directory"]
    STORE[("konae.sqlite<br/>internal installation records")]
    APPS[("apps/#lt;id#gt;/<br/>one app folder per app")]
  end
  KO --> STORE
  KE --> APPS
  KE --> STORE
  STORE -.-> OUT["Mail provider<br/>and other services"]
```

An installation has a main server process and one data directory. Functions may start child runner processes on demand. Owners reach Konae on the editor host, through the editor, the CLI or an agent's MCP client. Visitors, app users and other services reach the Kernel on each app's own host. Konae keeps owners, projects, conversations and credentials in `konae.sqlite`. The Kernel uses that same database for installation mail, transfers and App MCP grants. The Kernel keeps pending Calls and Notify intents in each app folder, while the installation mail queue tracks delivery. The legacy `calls.sqlite` remains until queue migration. The `kernel` binary is the Kernel alone, with no Konae in front.

## Kernel, Konae and the functions executor

The Cargo workspace under `kernel-rs` contains the Kernel, Konae, the backup library, the processing adapters and the Functions executor. Each runner and the preparer have their own Cargo workspace and lockfile. The Kernel owns app accounts, app authorization, SQLite, and runtime admission. Konae owns owner accounts and access to Projects. The executor supervises workers and sends bounded `konae-functions-ipc/7` messages. StarlingMonkey is the default runner. The Kernel uses its preparer before serving a published bundle. [ADR-0017](./adr/0017-typescript-functions-and-wasm-runner.md)

```text
kernel-rs/
├── kernel/              the Kernel library and binary
├── konae/               the Konae binary, which links the Kernel
├── backup/              snapshot and copy formats and storage
├── processing/          OCR and document render adapters
├── functions-guest/     module clients shared by both JavaScript runners
├── functions-executor/  worker supervision and the IPC protocol
├── functions-runner/    the deno_core worker binary
├── functions-runner-wasm/ the StarlingMonkey worker binary
└── functions-prepare/   the StarlingMonkey component preparer
```

`kernel` runs app folders under `<KONAE_DATA_DIR>/apps/`. With an unchanged artifact it keeps the installed release. When it opens a new folder or applies a changed artifact, it checks the release and plans the schema change if Actions is on. The browser SDK calls its runtime endpoint, `/_konae/mcp`. The standalone binary offers app commands such as `users`, `sql`, `maintenance` and `import` in `server/operator.rs`. Installation commands include `restore`, `reconcile`, `files-migrate` and `files-reconcile`. [Revisions and drafts](./reference/export-and-import.md#revisions-and-drafts)

The Functions interface, actor binding, action allowlist, replay behavior, and export boundary are documented in [Server functions](./functions.md).

`konae` is the platform. It starts the same Kernel with an `Installation` that adds its own stores. It adds the owner's MCP on `/mcp`, OAuth for MCP clients, owner accounts and their admission, optional Clerk sign-in, the `platform_guide` topics and the project list. When `KONAE_EDITOR_DIR` names it, it also serves the built editor on the editor host. It runs the same installation commands, and adds `owner-code-*` and `owner-account-*` commands that admit and suspend owners.

The editor in `src/` and the CLI in `scripts/konae.ts` talk to Konae over the owner's MCP. Both use `publishProject` in `src/deployments/release.ts` to send the candidate, ask for a plan and apply it. The Kernel checks the candidate again during release. `konae tool <name>` calls an owner tool by name.

The editor runs the Validation Gate before Apply and builds the candidate in the browser. The CLI and the script inside an exported folder can build on the local machine. They share the compiler and artifact assembler. Each still coordinates its own build. `konae dev` builds locally and runs the `kernel` binary on the app folder. [Current build contract](./adr/0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md) · [Local and preview differences](./divergences.md)

### Modules of `kernel`

The Kernel groups code under `kernel-rs/kernel/src/` by the decisions it makes. The server assembles the routes and workers. Capability modules own their rules and expose the operations that HTTP, MCP, and the commands call.

| Module | Owns |
| --- | --- |
| `server/` | Startup, route composition, runtime MCP, App MCP OAuth, transfers, middleware, and operator commands |
| `deployments/` | The live Deployment, publishing, artifact activation, and applied settings |
| `app_folders/` | Folder layout, source snapshots, startup from an app folder, import, and export |
| `app_recovery.rs`, `app_recovery/` | Confirmation and recovery of protected app stores and the app's availability |
| `app_accounts/` | Signup Policy, account verification, sessions, invitations, and Google sign-in |
| `app_data/` | App database connections, schema changes, Owner SQL, and app database backups |
| `actions/` | Action declarations, bindings, SQL rules, and execution |
| `files/` | File access policy, the app's index, upload, listing, reads, and deletion |
| `file_intake/` | Accepted file versions, email events, consumer jobs and their outcomes |
| `ftps.rs` | FTPS listener and delivery to the declared device or member destination |
| `ocr.rs`, `documents.rs` | Inputs and results for OCR and rendering. The processing adapters perform the calculation. Documents also owns its issued PDFs and read policy. |
| `functions/`, `function-operations.json` | Function manifests, operation grants, admission of HTTP, cron and Intake invocations, worker reuse and idempotency receipts |
| `execution.rs` | App, release and actor context, operation allowlists, transaction effects, and the bounded in-process dispatcher |
| `server/state.rs`, `server/startup.rs` | Assembly of installation state, workers, and runtime admission |
| `integrations/calls.rs` | Portable Calls records, accepted declaration and input, job handler, transport boundary, and guarded completion |
| `notify.rs`, `notify/` | Portable notice intents, per-recipient delivery state, and idempotent handoff to installation mail |
| `modules.json`, `modules/` | Module state, options, dependencies, reserved tables, migrations, and package components |
| `app_data/schema_change.rs`, `app_data/schema_transform.rs` | Registered table ownership, schema planning, and module migrations |
| `routing/` | Hostnames, domains, path addresses, pages, static responses, and SEO |
| `installation/` | Installation stores, source objects, mail transport, maintenance, and revocations |
| `copies.rs`, `copies/` | Installation copies and restore |
| `file_store.rs`, `file_store/` | Local and S3 blob adapters, storage limits, migration, and reconciliation |
| `usage.rs`, `usage/` | Usage, Signals, and Functions timing data |
| `refusal.rs` | Refusal codes, messages, and hints |

Keep decisions in the module that owns the state. For example, the file URL and the runtime MCP both ask `files` which files the actor may read. The blob adapter handles the bytes. Shared case files stay in `kernel-rs/kernel/src/` so the editor and Kernel can run the same examples.

### Modules of `konae`

| Module | Owns |
| --- | --- |
| `main.rs`, `state.rs` | Start the Kernel with Konae's routes, stores, and account settings |
| `database.rs` | Opens the shared installation database for Konae modules and reads its table columns |
| `mcp/` | Owner's MCP on `/mcp`, tool catalogue, scope checks, and audit. `mcp/catalog.rs` currently connects the installation hooks and initializes the shared store |
| `projects/` | Source revisions, release planning and apply, import, export, and catalogue confirmation |
| `owners/` | Owner accounts, admission, optional Clerk sign-in, OAuth, and sign-in pages |
| `conversations/` | Account-scoped editor conversations and their history |
| `editor/` | Serving the built editor from `KONAE_EDITOR_DIR` |
| `guide.rs` | The topics that `platform_guide` returns |

## The app folder

An app is one folder, laid out the same way on a laptop, inside a Kernel and in an export. `kernel-rs/kernel/src/app_folders/layout.rs` names every path.

```text
apps/<id>/
├── konae.json          app settings, identity and manifest
├── app/                sources, including text and binary assets
├── dist/               the Build Artifact the Kernel serves
├── server/             private Functions bundles, not served to browsers
├── data/
│   ├── database.sqlite # app rows, module state and pending Calls
│   ├── identity.sqlite # app accounts, sessions, challenges, invitations and API keys
│   ├── usage.sqlite    # Usage, Signals and scheduled runs
│   ├── files/          # file index and local uploads, unless a bucket holds bytes
│   └── secrets.sqlite  # signing secrets and the Google client
└── .konae/             installation state, never exported
    ├── deployment.json # project record and applied artifact metadata
    ├── backups/        # snapshots before import or on request
    ├── hostname.json   # generated hostname history
    ├── domain.json     # custom domain and proof
    ├── path.json       # path address
    └── maintenance.json # only while the app is in maintenance
```

A folder from `konae init` also carries developer files beside `konae.json`. These include `AGENTS.md`, `action-contract.md`, `actions.d.ts`, `compose.yaml`, `.env.example`, `package.json`, `tsconfig.json` and the scripts under `scripts/`. A portable folder carries the app settings, sources, built pages, and the data its modules use. An app with Functions also carries the private bundles in `server/`. Generated developer files are optional for the Kernel.

Inside Konae, `.konae/` keeps installation state and never leaves in an export. It contains the project record, applied artifact metadata, backups, address state and maintenance state.

The `<id>` is the project's ID, and it names the Deployment too. An export hands over everything above except `.konae/` and `data/secrets.sqlite`. It carries the app's accounts. It leaves its owner, sessions, email links and signing secrets behind, and its API keys arrive revoked ([ADR-0008](./adr/0008-an-app-leaves-by-export-and-returns-by-import.md)). The `kernel` binary starts an exported folder by writing its own `.konae/`.

`schema.sql` declares the app's schema. When the Kernel applies a release, it plans the change against the app's database. With `project_import`, a data-only import checks the incoming database against the installed release, and a combined import uses the incoming release. The standalone `kernel import` command uses `schema.sql` in the destination folder. A change that loses data requires the confirmation in its plan. [Schema change](./adr/0005-schema-sql-is-the-only-model-and-a-release-is-all-or-nothing.md) · [Import modes](./reference/export-and-import.md#import-into-an-existing-app)

## Who owns which store

```text
<KONAE_DATA_DIR>/
├── apps/<id>/              the Kernel: one app folder per app
├── konae.sqlite            internal records shared by installation services
├── calls.sqlite            the Kernel: legacy Calls rows awaiting app migration
├── transfers/              the Kernel: their bytes
├── files-store.json        the Kernel: which file store holds the bytes
├── mail-key                private mail fallback key, created by kernel startup or app commands on either volume
├── mailbox.jsonl           the Kernel: the development mailbox, with KONAE_MAIL_TRANSPORT=development
└── recovery-hold.json      the Kernel: only after a restore that could not read the revocation record
```

`konae dev` keeps test mail separately at `<app folder>/.konae/kernel/mail-testbox.jsonl`. The `mailbox.jsonl` above remains the live Kernel's development transport file.

| Store | Owner | Leaves with an export | Leaves with a copy |
| --- | --- | --- | --- |
| `apps/<id>/data/database.sqlite`, `identity.sqlite`, `usage.sqlite`, `files/` | The app | Yes | Yes |
| `apps/<id>/data/secrets.sqlite` | The app, on this installation | No | Yes |
| `apps/<id>/.konae/` | The installation | No | Yes |
| `konae.sqlite` | The installation | No | Yes |
| `calls.sqlite` | Legacy installation Calls awaiting migration | No | Yes |
| `.s3-sqlite-cache-v1/` | The Kernel on this volume, for closed S3-backed SQLite images | No | No |

Both binaries open `konae.sqlite`. The standalone Kernel creates no owner accounts. Each app retains its own databases and export boundary. Startup consolidates the legacy internal databases under the installation lock and retains the originals. See [Upgrade the internal database](./operate.md#upgrade-the-internal-database).

`KONAE_STORAGE_*` applies the existing SQLite/S3 recovery engine to the installation database and separate app stores. Stores have independent confirmation records; there is no transaction across all apps. Source objects upload and pass a read-back before the project revision records their reference in `konae.sqlite`. Saved and published sources have separate references. Generated artifacts can be absent after recovery, and a pending build keeps the app out of the served Deployments. See [the verified recovery scope](./operate.md#installation-storage-in-s3).

The portable unit is still the app folder. In a disk-only installation its files are authoritative. With installation storage the working folder can be incomplete while an app sleeps. Export opens the app through the Kernel and uses the same account, row and access rules as a running app. Copying an idle directory by hand can omit databases.

| Event | Work on the Kernel | What remains durable |
| --- | --- | --- |
| Ordinary S3 startup | Recover the installation and load routes and deadlines. Migration, pending operations and source recovery can still require work. | `konae.sqlite`, installation configuration and the catalog |
| Request, owner operation or due job | Concurrent callers share the opening. Check each S3 head and the publication before serving the app. | Four independent histories for business data, identity, Usage and secrets |
| Protected write | Commit locally and publish the confirmed change to S3 before reporting success. | The corresponding head references its snapshot and WAL history |
| Last operation finishes | After the idle window, drain Usage, release owned leases and close the databases. Only recoverable images enter the disk cache. | The same confirmed histories, even if the cache is empty |
| Scheduled copy | Capture the dormant app through its catalog entry and confirmed objects. | A historical recovery point with its own retention policy |

The installation still runs shared services and tracks due work. Idle apps need no periodic lease renewals. Storage settings belong to the operator and do not change the app contract. See [on-demand opening](./adr/0020-apps-open-on-demand-with-per-database-heads.md) and [operating the cache](./operate.md#installation-storage-in-s3).

Export and import hold the app in maintenance for the transfer and synchronize its mail receipts. If a notice has reached the installation mail queue but is still pending there, the transfer refuses with a count and asks the operator to drain that queue first. Handed-off terminal and uncertain outcomes travel with the app and are not retried. Intents that have not reached the mail transport stay portable and resume after import. For a move, keep the source in maintenance until the receiving Kernel takes over.

With `KONAE_S3_BUCKET` set, upload bytes live under `<app id>/<file id>` at the root of the installation's bucket. `data/files/index.json` in the app folder still decides which files exist and who may read them ([ADR-0009](./adr/0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md)). That file-only configuration leaves SQLite, sources and `dist/` local. Installation storage uses `KONAE_STORAGE_*`. With `KONAE_COPY_S3=1`, copies go to `copies/` in the [configured copy bucket](./operate.md#file-bytes-in-a-bucket). They carry their own file bytes, so a copy restores a file deleted after it was made.

The module inventory enumerates unique blob IDs and sizes from each registered provider. Export, import preflight, restore, copy, quota checks, cleanup and `files-migrate` use that inventory regardless of the Files switch. A failed inventory read stops cleanup before deletion. An archive can carry a module's private blob without adding it to the Files index or granting access through Files.

Documents and File intake register their own blob references. The Kernel checks the shared quota under the app lock before committing a reference. Documents keeps the frozen render inputs with its issue. File intake keeps each version's SHA-256 and confirms the upload after the version and consumer jobs commit.

For the portability test, render one receipt with template A and leave a second pending. Publish B, export and import on another machine with Files off. Disconnect the source. The first download must match its original SHA-256. The second must render with A's distinct content. For `files-migrate`, switch from S3 to local, disconnect the bucket and run reconciliation. Verify the stored hashes of the PDF and a pending FTP version. A separate quota test should race two uploads for space that can hold only one.

## A published app

```mermaid
flowchart TB
  V["Visitor or app user<br/>in a browser"]
  SV["Another service, or a program<br/>with an API key"]
  K["Kernel, on the app's own host"]
  V -->|"opens a page, after app sign-in<br/>when the app is private"| K
  V -->|"the page calls named Server Actions<br/>on /_konae/mcp"| K
  SV -->|"an HTTP route, proved by<br/>a signature or an API key"| K
  K --> AF[("apps/#lt;id#gt;/<br/>dist/ and data/")]
  K -.->|"queued email"| MP["Resend, SMTP or the<br/>development mailbox"]
  K -.->|"queued calls"| OS["Another app's route<br/>or an https service"]
```

Every request to an app arrives at the Kernel on that app's host. A browser loads the pages and then calls named Server Actions, and another service calls an HTTP route with its proof. The Kernel answers from the app folder, and email and calls leave later from its queues. The owner never comes in this way. The editor, the CLI and an agent reach the same app through the owner's MCP on Konae, as [One installation](#one-installation) shows.

Visibility and data authorization are independent.

| Deployment | Who can open the pages | Who can read data |
| --- | --- | --- |
| Public | Anyone | Only actors each Server Action allows |
| Private | App users signed in to this app | Only actors each Server Action allows |

On a public Deployment a visitor may call actions declared `anonymous`, and may list and read files marked public. On a private Deployment nothing loads or runs without an app session, except the HTTP routes of actions declared `anonymous`. A route answers the callers it declares. `kernel-rs/kernel/src/integrations/http.rs` resolves the caller before any SQL runs ([ADR-0013](./adr/0013-http-routes-take-named-callers-and-calls-leave-through-the-kernel.md)).

| Caller | Proof | Acts as |
| --- | --- | --- |
| Another service | The route's signature, under a signing secret of the app | A visitor, with no actor ID |
| A program the owner wrote | An API key that names the action, sent as `Authorization: Bearer` | A Runtime Actor with the key's ID |
| A signed-in person | The app session cookie | The app user |

The browser never receives a database credential, the SQLite file, a generic SQL endpoint or an owner capability. A page calls named Server Actions. The Kernel resolves the Deployment and the actor from the host and the session or key, validates the input, applies the action's access and the quotas, then runs its prepared statement. Developer tools can replay any browser request, so security never depends on hiding an SDK method or a button.

HTTP routes, declared pages and runtime MCP calls read the action declarations for the active Deployment. Each request still checks access against its actor. MCP distinguishes a malformed stored program (500) from an unknown action (404). The publisher installs the action program with the release under the app lock.

The owner side is a different trust domain. SQL on the live database, backups, export and import go through the owner's MCP, with the owner's permissions and Konae's audit log. An app session never authorizes an owner tool. A path under `/_konae/` that names no route of the Kernel answers 410 and points to the owner's MCP.

An upload is private to the app user who uploaded it unless the upload sets it public. With the `files` module option `fileAccess` set to `"app-users"`, every signed-in user of the app may read every upload, and only the uploader deletes one.

`GET /_konae/files/<id>` serves a file to a caller allowed to read it:

- a signed-in app user, from the app's own origin
- a visitor, for a public file of a public Deployment
- an API key that names the file's visibility

Only the uploader changes a file's visibility or deletes it. Nothing is served from the bucket, and no bucket URL reaches the browser.

Every verification, recovery and invitation link leaves through the queue in `konae.sqlite` ([ADR-0012](./adr/0012-email-leaves-through-one-queue-to-addresses-the-app-has-proved.md)). The transaction that issues a challenge writes its email job too. A worker in the Kernel sends due jobs, and retries a provider outage for about two hours. While the sender preflight refuses, signup and recovery answer 503 and nothing is queued.

A scheduled copy takes each app's locks, snapshots its SQLite files with `VACUUM INTO`, copies the rest of its folder and writes a manifest of SHA-256 checksums last. `restore` installs one copy into an empty data directory, verifies every checksum, signs out every session and agent credential, and ends every open email link. The Kernel writes suspensions and API key revocations made after the copy to each copy target as they happen. Restore applies them, or starts the installation in maintenance when it cannot read them.

A copy moves an installation for the same owner and keeps its API keys. An export moves one app, possibly to another owner. Importing it as a new app leaves keys from the origin behind. Replacing an existing app keeps the destination's keys.

## Isolation of hosted code

Every app runs on its own host. The host is `<slug>.<KONAE_HOST_SUFFIX>` when that name is free. It is `<slug>-<code>.<KONAE_HOST_SUFFIX>` when another Deployment already holds the slug or the name is one of the installation's own hosts. The editor runs on a host no app shares (`app.<domain>` when `KONAE_DOMAIN` is set).

An app may also answer on one custom domain its owner proved with a TXT record ([ADR-0014](./adr/0014-an-app-answers-on-its-hostname-a-custom-domain-or-a-path.md)). The Kernel resolves it to the same Deployment, so it is that app's origin too. Neither another app nor the editor can take it. `kernel-rs/kernel/src/server/security.rs` adds the headers below to every response, so a bare `kernel` sends them too.

`<domain>` is one origin that the installation home and every path address share. An app on a path address answers its pages, routes and runtime under `<domain>/p/<id>` or `<domain>/p/<name>`. So a script of one app can open another app's page in the same origin, read its DOM through `window.open`, and send another app's session cookie with a request to its runtime.

The Kernel refuses a runtime call whose Referer names another app's path. It does so only when the browser sends a Referer, so that check is not a boundary. The owner accepts this sharing when turning a path address on for an app with accounts or a private app. The isolation this section describes holds for generated hostnames and custom domains only.

App hosts get this Content Security Policy:

```text
default-src 'self'; script-src 'self' 'sha256-...';
style-src 'self' 'unsafe-inline' https://fonts.googleapis.com;
font-src 'self' data: https://fonts.gstatic.com;
img-src 'self' blob: data:; media-src 'self' blob: data:;
connect-src 'self'; form-action 'self'; frame-ancestors 'none';
object-src 'none'; base-uri 'none'
```

When the app needs the SDK, a fragment page inlines it and the compiled module. A whole-document page loads the SDK from `/runtime.js` and its modules from the app's origin. The Kernel hashes every inline `<script>` of each HTML response and lists those hashes, so exactly the scripts in the published file run. Inline event handler attributes, `eval`, `new Function`, WebAssembly, Blob scripts and scripts from other origins do not run, because `script-src` names neither `'unsafe-eval'` nor `'wasm-unsafe-eval'`.

- Styles allow `'unsafe-inline'` because apps write `style="..."` attributes through `innerHTML` and the artifact inlines `styles.css`. Google Fonts is the only other origin, because the templates import it. Neither font host can read app data.
- Images and media accept `blob:` and `data:` so a page can show bytes it built itself, such as a generated PDF or an image preview before upload.
- `connect-src 'self'` limits `fetch` to the app's origin, plus the origins the manifest's `connects` lists, at most 10. A request that needs a secret or a key is a call action, which the Kernel sends.

Every host sends `frame-ancestors 'none'` and `X-Frame-Options: DENY`. Konae's pages on the editor host, such as owner sign-in, get `default-src 'self'` with their script hashes. Its JSON and errors get `default-src 'none'`. When `KONAE_PUBLIC_ORIGIN` or `KONAE_MCP_ORIGIN` is HTTPS, every response carries `Strict-Transport-Security: max-age=31536000; includeSubDomains`. A custom domain gets `max-age=31536000` alone, because the names under the owner's domain are not the installation's.

`konae` serves the built editor on the editor host when `KONAE_EDITOR_DIR` names it, as the `konae` image does. The `kernel` binary never serves it. Vite serves it in development and in the Docker stack.

The editor's policy stops at `frame-ancestors 'none'`. Its preview is a `srcdoc` iframe that inherits the editor's policy, and esbuild, sql.js and the model providers the agent calls need more than `'self'`.

Under HTTPS the owner cookie is `__Host-konae_owner_session` and the app cookie `__Host-konae_app_session`, both `Secure`, `Path=/` and without `Domain`. The Kernel ignores unprefixed names under HTTPS, so an app cannot plant a cookie for another. The app cookie is `SameSite=Lax` and the owner cookie `SameSite=Strict`. Over plain HTTP, as in the local stack, the cookies keep unprefixed names and no HSTS is sent.

The owner's MCP, owner sign-in and the OAuth routes refuse a request whose `Origin` is an app host before they read a credential. The runtime endpoint refuses an `Origin` that differs from its `Host`, so one app's page cannot call another app's runtime. Each app keeps its own accounts, so its session means nothing to another app.

`tests/security-http.integration.test.ts` and `tests/security-auth.integration.test.ts` check each of these against a local Kernel. `bun run examples/product-fit/smoke.ts` opens every example in Chrome and fails on a policy violation.

## The editor preview

```mermaid
flowchart TB
  E["Editor and build agent"] -->|"draws the Capsule in"| P["Sandboxed iframe<br/>scripts and forms, no same-origin access"]
  P -->|"one private MessageChannel,<br/>the same runtime tools a published app calls"| H["Preview host in the editor"]
  H --> D[("SQLite WASM<br/>the preview's own test rows")]
  H --> A["Preview session<br/>Guest, Alice or Bob"]
  H --> F[("Preview file store<br/>in the browser")]
```

The preview iframe has `allow-scripts` and `allow-forms` but no same-origin access, so generated code cannot read the editor's storage or credentials. Each preview gets one private MessageChannel and calls the same runtime tools a published app calls. The build agent edits a candidate copy of the Capsule. It appears in Preview before Apply, with separate candidate rows, files and actor. Discard drops that state. Apply is available after the candidate builds and its preview host is ready. The Gate shows refusal details and remedies, and reports only the stages it checked. When PREVIEW_BEHIND skips row checks, the summary says so ([ADR-0007](./adr/0007-the-build-agent-edits-a-scratch-copy-and-operates-through-the-owners-mcp.md)).

The preview is a development boundary, not a sandbox for hostile code. It applies no Content Security Policy and has no HTTP routes, schedule timer, notice email, Usage store or call outbox. [Named divergences](./divergences.md) lists every difference.

## Two doors, one set of refusals

A Capsule meets two checks. The Validation Gate (`src/agent/gate.ts`, with the parser in `src/kernel/actions.ts`) runs in the editor before Apply. When Actions is on, the Kernel validates `actions.json` and `schema.sql` when planning or applying a release, including a new or rebuilt app folder. When Actions is off, the Kernel can accept both files missing. Durable storage can still initialize an app database. Both checks refuse a used module that is off with the same code and sentence.

Shared rules have case files that both test suites run, such as `module-use-cases.json`, `sql-rule-cases.json`, `action-cases.json`, `http-binding-cases.json`, `guard-cases.json`, `schedule-cases.json` and `call-cases.json`. Other case files cover one side only ([ADR-0004](./adr/0004-the-gate-and-the-kernel-refuse-with-the-same-code-and-words.md)). The query bound is `src/lib/query-bound.ts` on one side and its port in `actions/sql.rs` on the other.

An artifact holds pages and the files they load. The standard recipes in the CLI, editor and generated app folder use `src/lib/static-artifact.js` to decide which Capsule files become the artifact.

When the build needs the SDK, the builder checks whether the app entry can run. The [Validation Gate uses the same check](./gate-and-kernel.md#what-the-gate-does-not-check).

`kernel-rs/kernel/src/routing/artifact.rs` decides which file answers a path. It tries an exact file first, then `<path>.html` for a path with no extension, and `<path>/index.html` for one that ends in `/`. Under the default `pages` routing anything else answers 404 with the artifact's `404.html` or a small Kernel page. Under `spa` it serves `index.html`.

### A shared parser for action declarations

The two parsers can disagree about which rule failed first. Give them 101 actions with `bindings` missing from one. The editor parser reports the 100-action limit. The Kernel reports the missing field. A proposed Rust parser would return either the normalized action program or the first refusal with its code, message and hint. The Kernel would call it natively. The editor would load it as WebAssembly on the first Actions validation and pass the resulting program to Preview. Published pages would ship none of the parser. Each host would still check statements against its own SQLite database, and the Kernel would enforce runtime access.

The [validation experiment](./adr/0004-the-gate-and-the-kernel-refuse-with-the-same-code-and-words.md) measured a 178 KB gzipped prototype. Before replacing the TypeScript parser, measure cold validation in the editor and run both builds on the same corpus. Include files with multiple errors to verify refusal order, and valid files to compare bindings and the results that Preview and the Kernel return for the same actor and rows.

## The Kernel's design

The rest of this page is for people who change the Kernel. It maps every module, says what app authors must declare, and records the design rules each module follows.

### Complete architecture

This map shows how the Kernel serves apps, runs workers and talks to installation adapters. Blue boxes mark shared Kernel services. Each app keeps its own accounts, rows and access rules.

```mermaid
flowchart TB
  subgraph AUTHORING["Authoring on the owner's machine"]
    EDITOR["Editor and agent"]
    GATE["Validation Gate in the editor"]
    CLI["konae CLI"]
    BUILD["Build Artifact and optional Functions bundles"]
    EDITOR --> GATE --> BUILD
    CLI --> BUILD
  end
  USERS["Browser SDK · external clients"]
  DEVICE["Devices"]
  subgraph PLATFORM["Konae · owner operations"]
    OWNER["Owner accounts + OAuth + MCP"]
    PROJECT["Projects and source revisions"]
    CHAT["Conversations"]
    OWNER --> PROJECT
    OWNER --> CHAT
  end
  EDITOR --> OWNER
  CLI --> OWNER
  BUILD -->|"candidate for release"| OWNER
  subgraph KERNEL["Kernel · shared by all apps"]
    subgraph LIFE["Publication and app lifecycle"]
      REG["Module registry + contracts + data inventory"]
      RELEASE["Deployments + compatibility + coherent activation"]
      PORT["App Folders<br/>startup, export and import"]
      REG --> RELEASE
      RELEASE --> PORT
    end
    subgraph OPS["Installation storage and recovery"]
      RECOVERY["App Recovery<br/>protected app stores"]
      COPIES["Copies<br/>installation backup and restore"]
    end
    ENTRY["HTTP, MCP, Functions, cron, schedules<br/>resolve app + release + actor/job · admit authority and limits"]
    subgraph MODS["App modules · each owns its operations and permissions"]
      AUTH["auth<br/>accounts, sessions, invitations"]
      ACTIONS["actions<br/>named SQL, guards, actor bindings"]
      PAGE["page<br/>declared paths and parameters"]
      HTTP["http<br/>routes, keys and signatures"]
      MCP["mcp<br/>published query tools and app OAuth"]
      CALLS["calls<br/>outbound requests and completions"]
      FILES["files<br/>upload, access, list and delete"]
      FUNCTIONS["functions<br/>JavaScript and allowed operations"]
      SEO["seo<br/>canonical, cards, robots and sitemap"]
      DOCUMENTS["documents<br/>issue and download"]
      INTAKE["file intake<br/>versions and change events"]
    end
    subgraph COMMON["Shared Kernel services"]
      TX["App transactions + idempotency<br/>commit rows, receipts and effect intentions together"]
      BLOBS["Blob storage + quotas<br/>module-owned references"]
      JOBS["Tokio dispatcher<br/>turns by app, wake-up and recovery"]
      HANDLERS["Module handlers<br/>Calls, Notify, Documents and File intake"]
      INVENTORY["Registered data inventory<br/>reserved tables + versions + migrations + export components"]
      TIMER["Schedule + cron<br/>produce declared work"]
      MAIL["Notify + account mail<br/>recipient verification and delivery"]
      OBS["Usage + Signals + execution status<br/>operation counts and outcomes · Function latency"]
      ROUTING["Routing + static serving<br/>hosts, domains, paths and CSP"]
      RUNNER["Worker supervision<br/>timeouts, memory and bounded IPC"]
    end
    RELEASE --> ENTRY
    ENTRY --> MODS
    ENTRY --> ROUTING
    MODS --> COMMON
    REG --> INVENTORY
    INVENTORY --> RELEASE
    INVENTORY --> PORT
    INVENTORY --> COPIES
    TIMER --> ENTRY
    JOBS --> HANDLERS
    FUNCTIONS --> RUNNER
    TX -->|"after commit"| JOBS
  end
  PROJECT --> RELEASE
  USERS --> ENTRY
  subgraph ADAPTERS["Runtime and installation adapters"]
    JS["JavaScript runners<br/>StarlingMonkey and deno_core"]
    TYPST["Local Typst process"]
    FTP["Multi-app FTPS listener"]
    PROVIDERS["SMTP / Resend · HTTP services"]
    STORAGE["Local disk / S3"]
  end
  DEVICE --> FTP -->|"device destination credential"| INTAKE
  RUNNER --> JS
  DOCUMENTS --> TYPST
  MAIL --> PROVIDERS
  HANDLERS --> PROVIDERS
  BLOBS --> STORAGE
  subgraph DATA["Persistent state"]
    APPDATA["Per app<br/>sources + release + accounts + rows<br/>module state + pending work + blob references"]
    HOSTDATA["Per installation<br/>owners + projects + credentials<br/>bindings + delivery bookkeeping"]
  end
  TX --> APPDATA
  PORT --> APPDATA
  RECOVERY --> APPDATA
  COPIES --> APPDATA
  COPIES --> HOSTDATA
  OWNER --> HOSTDATA
  PROJECT --> HOSTDATA
  classDef evolved fill:#d9e6ff,stroke:#3159a3,color:#172b4d
  class REG,RELEASE,PORT,TX,JOBS,HANDLERS,INVENTORY evolved
```

The registry describes each module's state, reserved tables, format version and export components. Publication checks pending work against the candidate schema before activation. HTTP, MCP, Functions, schedules and cron resolve the app, release, actor or job, permissions and limits. Calls, Notify, Documents and File intake handle their own durable records through the shared dispatcher.

### What app authors must declare

Konae requires app authors to make backend decisions in the app's declarations. The Kernel enforces the accepted contract whenever the operation runs. Authors should receive access checks, resource limits, transaction handling and operational records by using that contract, without writing middleware for each app. Functions must use the same declared operations and verified identity.

| Author decision | Enforcement in the current Kernel | Benefit for the app |
| --- | --- | --- |
| Name an operation and declare its input bindings | Both validation doors check the declaration; the Kernel binds input to prepared SQL. The browser has no generic SQL endpoint. | Invalid inputs fail before SQL execution; the operation has a stable name for usage records. |
| Declare access and use the verified actor in row rules | The Kernel checks access and supplies actor bindings. Input cannot replace the actor. | Identity checks are shared by SDK, HTTP and Function calls. The app still owns its row policy. |
| Bound row reads and use declared queries or mutations | Validation requires bounded queries. Runtime applies result budgets, deadlines and SQL admission. GET Functions cannot invoke mutations. | Requests have resource limits without each author implementing them. |
| Request an effect through its module | Notify intentions commit with the mutation. Calls retains its accepted request and continuation. | The app does not need its own notification queue or recovery loop. |
| Declare a Function's allowed actions | The Kernel checks the allowlist and actor on each call. A POST with allowed actions requires an idempotency key and stores its receipt with the changes. | JavaScript cannot acquire additional authority; a replay cannot duplicate a committed Function mutation. |
| Keep app state in declared schemas and module-owned storage | The lifecycle code packages accounts, rows, module records and referenced blobs. | Moving the app uses the same export path as other apps. |

The Kernel records usage and execution outcomes on the supported operation paths, and Functions also records timing. Signals describe occurrences the author explicitly names. Operational telemetry must not require an app to emit its own Signal for every request.

### Contract work still needed

`authenticated` proves an identity, not the correctness of arbitrary row-filtering SQL. The Kernel cannot infer whether a table belongs to a household, an organization or every app user. The next access-contract work should require an explicit scope and allowed/denied examples that run through both doors and after import. It must preserve app-defined roles. Today the portable permission examples demonstrate these checks, but publication does not require every app to supply them.

Idempotency is currently guaranteed for the declared Function POST contract and internal durable work. Ordinary Server Action mutations do not acquire that guarantee automatically. A future mutation retry contract must define its key, scope and replay result before the Kernel accepts automatic retries.

Each new module must expose its operation name, outcome and resource use through the common execution path. Uniform cross-module timing and correlation are still extension work. The current Functions timing store is not a complete tracing system. The acceptance test for a module must invoke it through every supported entry, reject unauthorized input, exercise its budget, inspect its operational record and move its state to another Kernel. Missing runtime guarantees cannot be replaced by a recommendation in the app's README.

### Dependencies between the boxes

| Caller | Uses | Reason |
| --- | --- | --- |
| Files | Auth, blob storage | Account-owned uploads and byte storage |
| HTTP | Actions | Expose named actions through declared routes |
| Page | Actions, routing | Resolve declared page paths and parameters |
| SEO | Routing and published page metadata | Generate addresses and search metadata |
| Calls | Actions, durable work, HTTP transport | Commit an outgoing request and later apply its completion |
| Functions | Worker supervisor, explicitly allowed operations | Run app code with a fixed actor and bounded authority |
| Schedule and cron | Actions or Functions | Start the declared operation at its due time; committed effects wake their dispatcher |
| Notify | Mutation result, verified recipient, mail transport | Request an email after an accepted mutation |
| Documents | Actions, transactions, blobs, dispatcher, Typst | Freeze document input, render it and authorize downloads |
| File intake | Transactions, blobs, dispatcher | Accept a version and record its change for declared consumers |
| FTPS adapter | Files or durable Intake | Store a member upload as a private Files object or accept a device upload at one declared destination |
| Export, import, copies and cleanup | Every module's data inventory | Preserve live state and pending work, identify referenced bytes |
| Usage and Signals | Execution outcomes and declared signals | Report what happened without controlling domain decisions |

Functions requires Actions when its declaration invokes actions. Documents requires Auth when its access query requires an app session. Intake requires Functions when its consumer is JavaScript. A module's declaration determines these dependencies.

### The architectural changes

| Shared piece | Implemented behavior | Extension point |
| --- | --- | --- |
| Module registry | `modules.json` and the compiled registry own module settings, reserved table names, state versions and export components. Schema migration and SQL authorization consult registered names. | A module registers its tables, version, migration and export components once. |
| Execution and transactions | `execution::Context` carries the app, release, actor or job, typed job authority and allowed operations. Actions, Functions, schedules and Calls continuations use the same authority checks. Typed effects prepare receipts and Notify intents on the app transaction's connection. | New in-process handlers receive the context and connection-owned services without depending on a JavaScript engine. |
| Background execution | The compiled registry starts the Calls and Notify workers. The dispatcher gives ready apps turns by resource. Import and maintenance resume wake all registered handlers. | A module registers its handler and keeps its durable records, retry policy and transport adapter. |
| Publication and lifecycle | The publisher checks pending Calls against the candidate schema before activation. Static GET captures bytes and ETag under the lock for the same release, including rollback. | A module declares retained inputs and compatibility checks before adding a data migration. |
| Export and import | Registered reserved names and export components keep internal state known to schema migration, SQL authorization and portable packages, including when Actions is off. | New module state joins the registered inventory and the existing package path. |

Mail delivery remains at installation scope. New Calls live in each app's `database.sqlite` beside its rows. The Calls registry declares its table, format version and migration.

The offline queue migration transfers old installation rows into the app database, keeps each `callId`, and deletes a source row only after the app commit. Account mail and owner administration keep their respective identity and installation stores. A transaction spanning app rows and an effect must use the same SQLite database. Blobs are staged before that transaction and become visible through committed references.

#### Migrating the legacy queues

Operators can [migrate the legacy queues](./operate.md#migrating-the-legacy-queues) with the Kernel stopped.

### How another module is added

A module supplies declarations and their validation cases, typed operations with access checks, versioned state and the lifecycle hooks it needs. A module with background work also supplies a job handler. The Kernel provides an app-scoped execution context and only the services the operation declares.

Register modules explicitly when compiling the Kernel. Ordinary app logic uses Actions and Functions. A new native capability adds a module and its tests. The architecture succeeds when that addition leaves unrelated modules' implementations intact and the existing publication, export and dispatch paths handle it through the registered contract.

| Module responsibility | Registration point |
| --- | --- |
| Settings, internal tables and portable format | `modules.json`, with validation cases and the module's migration code |
| Rows and effects in one commit | `TransactionEffect::prepare` on the supplied app connection |
| Work after the response | A handler in the compiled registry, durable app records and a dispatcher resource |
| Stored bytes | A blob-reference provider in `modules`; Files keeps its own download ACL |
| Retained SQL requirements | A compatibility hook called by `modules::check_pending_work` inside the candidate schema transaction |

Documents and File intake register private blobs and durable work. FTPS feeds the intake operation. App MCP publishes selected query Actions under the app account's authority. Each module follows the existing publication, permissions and portability checks.

### Dependencies between app modules

A Function coordinates the workflow its app declares. For example, an Intake Function can open its accepted file, extract text with OCR and pass the result to a named Action. For a signed-in request, Files checks the actor. For Intake, the accepted event determines which file or attachments the Function can open. The OCR adapter processes those bytes and Actions checks bindings and commits the rows. Finish module I/O before the first Action opens the POST transaction. A file saved earlier in the invocation has its own receipt and survives an Action rollback.

Use a typed adapter when a module delegates an operation to another implementation, such as local OCR or the OCR sidecar. Keep delivery guarantees in the receiving module. SMTP and webhooks hand an event to File intake, which stores the bytes and job before acknowledging delivery. The email Function receives message metadata and can open attachments from that delivery. An FTPS device destination can also feed a Function through a declared consumer such as `ftps:scanner`. The Function receives the accepted file version and its bytes. [Function operation guarantees](./functions.md#what-each-await-guarantees)

A dependency follows a declared operation. A Function that calls a Server Action needs Actions. One that returns text can run alone. A module that shares blob storage with Files can run with Files off.

| Operation | What happens |
| --- | --- |
| Issue a document | An Actions mutation returns the document ID, recipient and snapshot. Before commit, Documents records the pending issue on the same SQLite connection and pins the template, fonts, assets and compiler version. Rollback cancels both writes. After commit a worker renders the PDF. Retries publish one result per issue ID. Downloads run the app's access query for the current actor and serve the stored PDF. |
| Receive a file | One FTPS listener maps each credential to one app destination. A member destination requires auth and Files, issues a 10-minute credential for one confirmed upload, and keeps the Files object private to its owner. A device destination issues a permanent rotatable credential for one destination and records uploads as durable Intake data without enabling `file-intake` or `actions`. The legacy listener still accepts credentials bound to a published File intake source. |
| Process a file | A direct Action consumer commits its mutation and completion in one transaction. A Function consumer gets one automatic attempt against the release recorded at acceptance. After an interrupted attempt, Intake records an uncertain outcome. |

See [File intake](file-intake.md) for source and consumer declarations and [FTPS](ftps.md) for destination rules.

Keep module records in Kernel-controlled tables. When a mutation promises an effect, give the module a typed way to append its record to that mutation's transaction. App SQL must have no direct write access to those tables. After a move, existing PDFs remain readable and pending work resumes once its required renderer is available. Configure the listener at the destination installation and issue device credentials there.

### Compatibility across Kernel versions

The compiled registry is the source of reserved table names, module data versions, migrations and export components. Schema planning applies a module migration only when its registration is present. SQL authorization denies app writes to registered internal tables, and package export asks each registered module for its data components even when Actions is off. A module can therefore retain private state without enabling the app's SQL interface.

Publication checks the candidate release against durable work before switching the active database or artifact. Pending Calls keep their accepted declaration and input. The publisher prepares each continuation against the candidate schema and refuses incompatible changes with `schema.pending-work`. Static GET reads access rules, bytes and ETag while holding the shared app lock, so a successful switch or rollback cannot mix revisions. These checks run in the normal plan, publish and serving paths.

An unknown module explicitly set to `on: false` can remain in the folder without being executed. An active unknown module is refused. An exported package also declares versions of its module data, and import rejects unknown or unsupported declared data versions. Older packages without that field follow the existing package validation path. These checks do not make an older Kernel understand a new active capability.

### Background dispatch in use

Pending Calls and Notify intents live in each app database. The in-process dispatcher keeps bounded, deduplicated queues of ready app IDs and gives each app one turn. Calls and notice handoff have separate resource queues. Their handlers claim durable work from the app database, and the mail transport keeps its own installation queue and worker. Each module defines when its job has succeeded. Workers receive references to stored bytes.

Each module admits at most 1,000 pending jobs of its handled kind per app. Producers signal after committing. Startup checks served apps once to recover lost signals, while import and maintenance resume signal the affected app. Each resource keeps at most one queued entry and one retry timer per app. There is no fixed cap that drops wake-ups when many apps become ready. A handler takes one job and returns the app to the queue if more work remains. Failed reads use the same retry timer with backoff. Idle apps need no repeated scans.

Notice handoff uses the installation mail queue and its separate worker. Mail reconciles changed recipient outcomes in batches and records which results reached the app database. A confirmed result causes no further app writes until its delivery state changes.

When moving an app, recover its pending internal work and coordinate the handover before resuming external deliveries. An SMTP server may already have accepted a message when the sender loses its connection.

### Local workers and scaling

A self-hosted installation starts one serving process. Its Rust code uses Tokio to coordinate I/O, timers, work admission and child processes. Keep reads and short mutations on the request path. Use Tokio's blocking pool for short blocking calls and bound how many run at once. For work that needs its own memory limit or must stop at a deadline, the Kernel starts and supervises a local child process. The operator starts the same service in either case.

Use the existing dispatcher for durable work. Each module keeps its own job records and decides when work is complete. Give ready apps turns and bound concurrent jobs by app and installation. Functions and scheduled Functions share the same runner and the worker limits `KONAE_FUNCTIONS_INSTANCES` and `KONAE_FUNCTIONS_APP_SLOTS`. Keep the current cron order within an app.

Documents runs up to two renders at a time and one per app. Its handler sends a local Typst process the frozen input, template and assets for one render attempt. The Kernel remains the sole writer of the app folder. It checks the result and commits it only while that attempt is current. A retry keeps the same emission ID. File intake uses the shared dispatcher for Action and Function consumers. MCP reads continue through the app's Actions.

Check this design by filling one app's render slots while another serves reads. Measure read latency and render wait time. Stop a render process mid-job, then check that a retry produces one PDF and that a late result cannot replace it. If render capacity later limits an installation, a remote worker can take the same render inputs and return the result to the owning Kernel. If contention comes from the app's database or its total load, [move the app to its own Kernel](#when-one-app-needs-its-own-kernel).

### Functions execution

`functions/manifest_artifact.rs` checks declarations and reads bundled handlers. `functions/http.rs` selects the Deployment and authenticates the request. `execution::Context` pins the app, artifact release, actor and operation allowlist. Actions, Functions, scheduled mutations and call continuations use that authority check. `functions/invocation.rs` keeps the Function transaction open across its declared actions, and its typed `FunctionReceiptEffect` writes the existing idempotency receipt on that same connection before commit. Actions run synchronous SQL directly. A Function reuses its connection, budget and admitted app and installation slots for every action it groups.

`execution::prepare_effect` checks for an open SQLite transaction before calling the module's `TransactionEffect` hook. The handler uses that connection for all its work. It performs no network I/O, opens no nested transaction and acquires no second SQL slot. Function receipts and notice intents use this hook. Calls persist their accepted declaration and input in the app database. After commit, the dispatcher wakes their module handlers. A Calls result commits only while its app, accepted release, operation ID and attempt still own the job. Notify delivery keeps its durable intent and per-recipient outcome in the app database, then transfers it idempotently to the installation mail queue.

A standalone HTTP host could use the worker runtime once it has a second caller. That host would mount validated bundles and supply the capabilities it allows. Konae's app identity, Server Action permissions, and data rules belong to the Kernel host.

### One revision per request

The artifact handler, declared page paths, Runtime MCP and Functions pin the release for their work. HTTP Actions select the route before taking the database lock. That path still needs a check that the selected release is current when the action starts.

The artifact handler resolves the app before acquiring its shared `serve:{id}` lock. It checks the address again under that lock and requires the same app ID. The handler keeps the lock while it builds the response, including when a declared page path runs an Actions query.

For a normal publication, the Kernel first validates the candidate and prepares any Functions. It then acquires exclusive `publish:{id}` and validates again. At activation it takes exclusive `serve:{id}` and then the app database lock through `lock_release_switch`. It switches the staged artifacts and confirms the release before replacing the live Deployment. A protected app can require recovery after confirmation fails. [S3 storage and recovery](./operate.md#installation-storage-in-s3)

A release with identical `schema.sql` and schema-transform declarations checks pending Calls against the live database and skips the database copy. Other schema changes use a staged database. The Kernel prepares pending Calls continuations against the target schema. A continuation that no longer prepares blocks publication with `schema.pending-work`. Finishing the job permits the owner to plan and confirm the change.

An import that replaces a publication also updates the Project catalogue. For local storage, the Kernel keeps the serving, database and identity guards through catalogue confirmation and records the import in the same transaction. The local import journal pauses the app during the operation. On refusal or restart before confirmation, `app_folders/import_local.rs` restores the previous app and removes stores that the failed import created. On restart after confirmation, it keeps the imported app. Recovery removes the journal and preserves maintenance set by the owner. For a protected app, Installation resumes confirmation through its S3 recovery journal. Read a publication receipt by plan ID with `release_read`. `project_inspect` shows the current Deployment.

### Refactor acceptance

Each worker result must name the app, accepted release, operation ID and attempt. The Kernel commits a result only while that attempt still owns the job. A retry or restart must keep the accepted declaration and input. The durable Calls and Notify handlers carry these ownership checks through their normal dispatch and completion paths.

Publication tests must read a response body and its ETag from one release, then repeat after a failed switch. A Calls test must enqueue under release A, publish release B, export and import the app, then deliver the saved A request and continuation.

The portable Club permission case binds `notes.mine` to a freshly authenticated app actor and the row rule `notes.user_id = actor.id`. It runs allowed and denied reads against the imported database on the receiving Kernel. Its synthetic fixture is part of the tested source revision and stays outside `dist/`. The replay reports the fixture/source revision digest separately from the active artifact release. A host account does not replace the app's row decision.

## When one app needs its own Kernel

App folders separate data. SQLite's memory limit applies to the whole process, including owner sign-in and the mail queue. Runtime SQL takes per-app and installation admission slots. A transaction keeps its slot through execution, including grouped Function actions and durable continuations. One admitted query can still consume the shared SQLite memory budget. [Limits](./limits.md)

Use two local apps to decide when to split. Measure errors and p95 latency for an ordinary read on B and for owner sign-in, first at rest and then while A runs its normal report. If a single report still breaks the installation's latency or availability target, try moving A's whole folder to a Kernel with its own memory budget and one writer. This preserves local SQL transactions and the existing app format. An SQL worker process would add a protocol for transactions and cancellation. Consider it if moving whole apps proves too costly. A separate machine becomes useful if the two processes still contend for CPU or disk.

Today the owner can move an app with maintenance, export and import. Automatic placement would also have to route runtime traffic and owner operations to the same Kernel, arrange backups, and transfer responsibility for pending deliveries before resuming them. App accounts and rules travel with the folder. Installation mail queues and owner credentials have their own lifecycle. [Export and import](./adr/0008-an-app-leaves-by-export-and-returns-by-import.md)

## Known gaps

- No per-app CPU quota. Request rates, rows, statement time, database size and file size and total have limits ([Limits](./limits.md)).
- Uploads are not checked by their magic bytes. The file path serves only raster images inline and everything else as a download.
- `"access": "granted"` is refused by both doors until the Kernel supports deployment grants.

## Read next

- [Operate an installation](./operate.md)
- [The Gate and the Kernel](./gate-and-kernel.md)
- [Server functions](./functions.md)
- [Releasing](./releasing.md)
- [Decision records](./adr/README.md)

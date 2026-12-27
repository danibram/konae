# CLI

The `konae` command creates app folders, runs them locally, publishes them and moves them between installations. This page lists every command.

Each section below gives a command's usage first, then what it does, then its options and details.

For the path from an empty folder to a published app, follow [Edit the app's files with the CLI](./guides/edit-files-with-the-cli.md) first.

## Install

Download the CLI for your platform from a [Konae release](https://github.com/danibram/konae/releases) and copy it to a directory on PATH. The macOS arm64 CLI requires macOS 13.0.

To build it from a checkout, run `bun run scripts/build-konae-binary.ts`. The script writes `out/konae-<version>-<os>-<arch>`.

```sh
konae <command> [options]
konae help
```

The examples use `bun run konae --` from a repository checkout. With the compiled binary on PATH, remove `bun run` and the separator `--`.

**Which Kernel the CLI runs.** The compiled CLI downloads the Kernel binary for its version and verifies its SHA-256 against `SHA256SUMS`. From a checkout, `dev` uses that checkout's Kernel and builds it with Cargo if it is absent. Set `KONAE_KERNEL_BIN` to use a local Kernel with either CLI.

## Commands

| Command | What it does | Owner credential |
| --- | --- | --- |
| [`init`](#init) | Writes a new app folder | None |
| [`dev`](#dev) | Runs the folder on a local Kernel | None |
| [`test`](#test) | Drives the test controls of a local `dev` Kernel | None |
| [`events`](#events) | Lists email, calls, scheduled runs, routes and Signals | None, except with `--prod` |
| [`sql`](#sql) | Runs SQL on the folder's data | None, except with `--prod` |
| [`build`](#build) | Builds the pages and Functions locally or on the installation | With `--remote` |
| [`contract`](#contract) | Writes the Action Contract | None |
| [`conform`](#conform) | Checks a Deployment against the contract | None. It takes the app's own credentials as flags |
| [`login`](#login) | Saves an owner credential in the folder | It creates one |
| [`publish`](#publish) | Publishes the folder | Yes |
| [`pull`](#pull) | Downloads saved sources and published data | Yes, with `export_data` |
| [`rehearse`](#rehearse) | Checks the current sources against pulled data | None |
| [`schema fingerprint`](#schema-fingerprint) | Prints a fingerprint of the schema or the database | None |
| [`push`](#push) | Replaces the published data with the folder's `data/` | Yes, with `publish` |
| [`export`](#export) | Writes the app folder into an empty folder | None, except with `--with-data` |
| [`domain`](#domain) | Shows, sets or clears the custom domain | Yes |
| [`hostname`](#hostname) | Shows or moves the generated hostname | Yes |
| [`secret`](#secret) | Sets and lists signing secrets | Yes |
| [`tool`](#tool) | Calls one tool of the owner's MCP | Yes |

## Credentials and the installation

`init`, `dev`, `build`, `contract`, `conform`, `export` without `--with-data`, and `sql` and `events` without `--prod` need no owner credential.

`publish`, `pull`, `push`, `domain`, `hostname`, `secret`, `tool`, `export --with-data`, and `sql` and `events` with `--prod` read a credential from `<folder>/.konae/credentials.json` or `KONAE_MCP_TOKEN`. Check its actual permissions with `tool session_inspect`. `push`, `secret` and `hostname` also need an installation credential. Never put a token in app source.

`--url` names the installation URL, which is the editor origin. `KONAE_URL` sets the default for `login`. Without it, `login` uses `http://localhost:4173`. Other remote commands use their `--url` or the installation saved by `login`.

A saved credential is valid only for the installation it was issued for. To use `--url` with another installation, log in to that installation first or set `KONAE_MCP_TOKEN` to a credential issued there.

## Three things named konae

| Name | What it is | Where it runs |
| --- | --- | --- |
| Konae | The platform, which holds the editor, owner accounts and the owner's MCP on `/mcp`. | `bun run dev:local`, Docker Compose |
| This CLI | The compiled Konae CLI. | `konae`, or `bun run konae --` in a repository checkout |
| The server binary | The binary with operator commands such as `owner-code-create`. The CLI directs you to that server binary when you enter a server command. | The checkout's debug build under `bun run dev:local`, `docker compose exec --user konae kernel konae <command>` under Compose |

## init

```sh
bun run konae -- init --dir ./my-app [--name 'My app'] [--template <id>] [--design-system neutral|refugio|linear|pasaje] [--accent '#RRGGBB']
```

Writes an app folder into an empty folder, without a credential or a Kernel. Its first `publish` registers the project on the installation.

Pick an [app design](./design-system.md#in-published-apps) independently of the template. For example, `konae init --dir bookings --template form --design-system linear --accent '#146c60'` gives the public form compact controls and a green primary button. Quote the color so the shell keeps the hash.

The templates are the editor's: `tasks`, `notes` (the default), `members`, `form`, `webhook`, `digest` and `gallery`.

`init` writes:

- `konae.json`;
- the template in `app/`;
- `AGENTS.md`, `action-contract.md` and `actions.d.ts`;
- `compose.yaml`, `.env.example` and `.gitignore`;
- `package.json` and `tsconfig.json`;
- `scripts/build.mjs`, `scripts/static-artifact.mjs`, `scripts/local-builder.mjs` and `scripts/runtime.js`.

`build` creates `dist/`. `init` does not create `data/`. `.gitignore` keeps `data/`, `.env` and `.konae/` out of Git.

The CLI uses Konae's standard recipe for newly initialized apps. Run `konae build` to install dependencies and compile in the guest.

## dev

```sh
bun run konae -- dev --dir ./my-app [--port 8796] [--events-port 8797] [--reset] [--confirm-schema <confirmation>]
```

Checks types and builds with Bun 1.5.0, the version that `konae build` uses in its guest, and starts the matching `kernel` binary with a private copy of that build's sources, pages and Functions. When a source file in `app/` or the settings in `konae.json` change, `dev` builds again and switches the Kernel to the new copy. A failed build leaves the current Kernel running. If the Kernel rejects the new copy at startup, `dev` restarts it with the previous copy. Local accounts and rows stay in `data/`. Each build updates `actions.d.ts` beside `konae.json`, which types `miniapp.actions.call`.

The Kernel checks the copy as a release and brings the local `data/database.sqlite` to the schema in that build. The local Kernel needs no owner account or connection to production.

**Schema changes.** A change that loses data is refused with the plan's confirmation. Run `dev` again with `--confirm-schema` and that confirmation to apply it.

`dev` builds on the host with the Bun inside the compiled CLI, so a computer needs no other copy. A recipe script that names `bun` runs that copy too. From a repository checkout, run the CLI with Bun 1.5.0 or later. Development bundles are not minified and use the development version of React. `dev` accepts a declared recipe or a legacy root script. Install the packages the app imports before starting it. A legacy root script runs in a temporary copy with the installed dependencies available. The Kernel opens the settings and app declarations left in that copy, alongside the built pages and Functions. When you edit the app during the build, `dev` queues another build with the edits.

**Which Kernel.** From a checkout, `dev` uses that checkout's Kernel binary and builds it with Cargo if absent. The compiled CLI downloads the Kernel release for its version and verifies it against `SHA256SUMS`. Set `KONAE_KERNEL_BIN` to use a local binary.

**Local passkeys.** For an [app with passkeys](./guides/manage-modules.md#choose-passkeys), `dev` prints the local enrollment command. Apps that allow password sign-in keep their email test flow. Start once to prepare the folder. Stop the server, run the printed command and restart with the same hostname and port. Open the returned link within seven days and confirm on your device.

For a standalone Kernel, use the same data directory and origin as the server. Stop it before running these commands. Add `--app <app-id>` when the installation serves multiple apps.

| Command | Effect |
| --- | --- |
| `kernel users` | List accounts and credential IDs. |
| `kernel passkey enroll "Dani"` | Reserve a new account and get an enrollment link. |
| `kernel passkey add <user-id>` | Issue a one-time link that requires the active user's own session. |
| `kernel passkey restart <user-id>` | Replace a pending first enrollment link. |
| `kernel passkey revoke <user-id> <credential-id>` | Revoke that credential and close the account's sessions. |
| `kernel passkey reset <user-id>` | Revoke all passkeys and issue a new link for the same account. |

Local access to these commands lets an operator take over a personal account. Keep links private. Restart the server before opening one. `kernel enter` cannot open an account without email.

**The email test account.** The app keeps the Signup Policy in `konae.json`. When it is not Open and the app holds no account yet, `dev` invites `test@example.com`. It waits up to 15 seconds for the invitation to reach the mailbox and prints `Test account: open <link> and choose a password.`

When the app holds an account, as after `--reset` with pulled data or on a second run, it invites no one. For another address it prints the `kernel` binary's `invite` command.

**Email.** Its email, notices and invitations included, goes to `.konae/kernel/mail-testbox.jsonl`.

**Files.** Files are limited as on a Kernel, 2 MiB each, and `KONAE_FILE_MAX_BYTES` raises that. The quota for all files is 1 TiB unless `KONAE_FILES_QUOTA_BYTES` names another, so `--reset` can import the files of a published app.

**Test mode.** Every `dev` run uses local test mode.

- The Kernel binds to loopback and uses the folder's `data/` and local file store.
- It captures call actions without resolving or contacting their targets.
- It pauses schedule timers.
- It refuses Google sign-in.
- The browser's `connect-src` allows only the app's own origin, even when `konae.json` declares `manifest.connects`.

Test mode does not sandbox npm build scripts or other commands you run from the shell.

**Reset.** `--reset` imports pulled data after backing up local `data/`, or empties `data/` when there is no pull.

1. It acquires the folder's lifecycle lock and checks that no local Kernel is still serving the app.
2. It backs up `data/` and the local call and mail queues under `.konae/backups/local-reset-<executionId>`.
3. It imports the pulled data, or empties local data when no pull exists.
4. It retires pending calls and email jobs after the data change.

Its result names the backup, reset and snapshot IDs, and the retired call and email counts. If reset fails, it restores the data and queues from the backup. Stop the running `dev` process before another reset.

## test

```sh
bun run konae -- test --dir ./my-app status
bun run konae -- test --dir ./my-app calls
bun run konae -- test --dir ./my-app schedule <action>
bun run konae -- test --dir ./my-app schedule cron:<id>
bun run konae -- test --dir ./my-app intake <source> --path incoming/photo.jpg --file /tmp/photo.jpg [--delivery-key camera-00042]
bun run konae -- test --dir ./my-app reply <call-id> --stdin
bun run konae -- test --dir ./my-app scenario tests/payments.json
```

These commands require a local `dev` Kernel with test controls.

| Subcommand | What it does |
| --- | --- |
| `status` | Reports the mode and paused schedules, including cron jobs |
| `calls` | Lists calls awaiting a reply, calls waiting for retry backoff with `nextAttemptAt`, and continuations whose outcome was interrupted |
| `schedule <action>` | Runs one scheduled mutation |
| `schedule cron:<id>` | Runs the job in `app/crons.json` through the configured Functions runner |
| `intake` | Accepts a completed local file through the declared source, and returns after the version and consumer jobs commit |
| `reply` | Answers one awaiting call |
| `scenario` | Answers awaiting calls from a scenario file |

### Reply to a call

`reply` reads JSON from stdin or `--file`. A response names the `responseNumber` shown by `calls`. It supplies either an HTTP `status` with a JSON `body`, or a transport `error`:

```json
{"responseNumber":1,"status":200,"body":{"id":"receipt-42"}}
```

HTTP 408, 425, 429 and 5xx responses, plus retryable transport errors, use the Kernel's retry schedule. A call gets at most five attempts. Retry waits are 30, 60, 120 and 240 seconds. Reply again only after `calls` shows the next `responseNumber` as awaiting.

A duplicate, a stale response number or a call ID from another app leaves the outbox unchanged.

### Scenario files

A version 1 scenario file matches each response to exactly one awaiting call, by action name and a subset of its call record. Each step supplies one response:

```json
{
  "version": 1,
  "responses": [
    {
      "action": "orders.send",
      "match": {"input": {"orderId": "order-42"}},
      "response": {"responseNumber": 1, "status": 200, "body": {"id": "receipt-42"}}
    }
  ]
}
```

Store scenario files under the app folder's `tests/`. A scenario refuses to guess when a step matches zero or multiple calls, or names a stale response number. For retry sequences, inspect `nextAttemptAt` and submit each response number after the call becomes awaiting again.

### The events page

The page `dev` prints on its next port shows local email, calls, schedule runs, routes and Signals. `konae events --dir ./my-app` reads the same local records. Neither the page nor `konae events` without `--prod` targets production.

Its schedule and reply controls use a random token in the URL fragment. They check the loopback host and request origin, and require the token in a request header.

### Interrupted continuations

An interrupted continuation has `then.state: "interrupted"`. The Kernel cannot know whether its mutation committed before a process stopped, so it does not replay it. Reset local data and retest the workflow before relying on the result.

## events

```sh
bun run konae -- events --dir ./my-app [--follow] [--json] [--days 7] [--prod]
```

Lists what the app did besides answer its page: email, calls to other services, scheduled runs, routes and Signals, oldest first. While `dev` runs, the same list is a page on the port after the app's.

Locally an email shows its recipient and text, because nothing is sent.

| Option | Effect |
| --- | --- |
| `--json` | Prints one object per line |
| `--follow` | Keeps printing |
| `--prod` | Reads the published Deployment. Nothing else does |

## sql

```sh
bun run konae -- sql --dir ./my-app [--prod] [--url <installation URL>] ("<statement>" | --file <file.sql>)
```

Runs SQL on `data/database.sqlite` with the `kernel` binary's `sql` command, the function `database_execute` calls on Konae. Use it to look at the exported data's rows after a schema change. Only `--prod` reaches the published Deployment, through `database_execute`.

## build

```sh
konae build --dir ./my-app [--standard] [--offline] [--jsonl]
```

Konae snapshots `app/` and builds in a disposable Linux guest. A successful build writes pages into `dist/` and declared Functions into `server/`. A failed or cancelled build keeps the previous result. The command needs no browser, Konae account, or host npm installation.

Konae mounts the verified Bun 1.5.0 executable at `/opt/konae/bin/bun` when the Unkernel build guest boots. The mount is read-only. You can prepare the toolchain for offline use with `konae build-profile --verify-toolchain`.

The standard build runs `bun check` and bundles pages and Functions with Bun, including their npm imports. If you supply `app/tsconfig.json`, Konae checks its referenced projects and includes declared Function entries even when `include` only covers the page. The type check uses TypeScript 7. If a project names an option that version removed, Konae checks it with the closest option that remains. For example, `moduleResolution: "node"` is checked as `"bundler"`, and `target: "ES5"` as `"es2015"`. Your file does not change.

A page cannot import a Node.js module such as `fs` or `node:path`. The build stops and names the file. A page can import an npm package with the same name once it is installed, and a package can replace the module through the `browser` field of its `package.json`.

When the Capsule declares npm dependencies, commit its `package-lock.json` in version 2 or 3 format. A guest with access to the public npm registry converts that lock to a temporary `bun.lock` and runs `bun install --frozen-lockfile --ignore-scripts`. The app folder keeps its original lock. A second guest without Internet access runs `bun install --offline --frozen-lockfile` from the cache. Root lifecycle hooks and custom recipes still run through `npm run`. A custom recipe chooses its own bundler.

Run the first build with registry access to populate Bun's cache. An old npm cache cannot supply that build. Use `--offline` for subsequent builds to require cached tools and packages.

The default uses the recipe in `app/build.json` when present. Use `--standard` for the built-in recipe on a Capsule without `app/build.json`. To compile a custom root script, move its files and lock into `app/build/` and list them in `app/build.json`. For native development with a legacy root script, use `konae dev`.

Put TypeScript options and aliases for the standard build in `app/tsconfig.json`. Konae checks types and bundles pages and Functions with that file. For example, set `baseUrl` to `"."` and map `"@app/*"` to `["src/*"]`. An `extends` entry names a relative JSON file such as `"./config/base.json"`. Keep these files and the paths they reference inside `app/`. They travel with the source snapshot through exports and managed builds.

To migrate a custom root `tsconfig.json`, move its build options and any extended files into `app/`. Update paths relative to each moved file. For example, change `app/src` to `src` in a file you move directly under `app/`. Native development can still use a root configuration. A build in Unkernel asks you to migrate it, and a local draft export warns when it leaves that configuration behind. A folder with the generated root defaults can build as before. A declared recipe can still list its own root configuration under `app/build/`.

Use `--jsonl` to read both output streams as JSON Lines records on stdout. The final `result` includes the artifact inventory on success. Exit codes are 0 for success, 1 for failure and 130 after cancellation.

On an installation with managed builds, run `konae build --remote --dir ./my-app --url <installation>` to build there. Use a credential with `read` and either `write` or `publish`. Creating a project also requires an unscoped `write` grant. The remote build prints the reference and SHA-256 digests for review and publish. With `--jsonl` they appear in the terminal record.

For a published project, run `konae pull` before editing a new folder. If the editor saves a newer revision, the remote build asks you to pull again. Pull stages the incoming sources when the folder has local edits, so you can reconcile them before building. Before a project's first publication, the installation can build a folder that matches the saved draft.

## contract

```sh
bun run konae -- contract --dir ./my-app [--out <folder>]
```

Writes `action-contract.json`, its schema, `action-contract.md` and `actions.d.ts`, from `app/actions.json` and `app/schema.sql`.

`actions.d.ts` types `miniapp.actions.call` by action name, input and the columns a query returns. A page written in TypeScript reads it when the folder's TypeScript configuration includes it. So does a JavaScript page whose `jsconfig.json` sets `checkJs`.

## conform

```sh
bun run konae -- conform --url <app URL> --contract ./my-app/action-contract.json [--token <app session>] [--key <API key>] [--secret <name>=<value>] [--inputs <file>]
```

Calls every action and checks the answers against the contract. It runs each mutation once, so point it at a test Deployment. [Action Contract](./reference/projects-and-releases.md#action-contract) explains each check and option.

## login

```sh
konae login --dir ./my-app --url http://localhost:4173 \
  [--browser [--no-open]] \
  [--manage-users] \
  [--export-data] \
  [--verify-from <mailbox.jsonl>]
```

Signs the owner in and saves a token for the folder. Ask for every permission now, because a delegated token cannot widen itself later. The flags are the only way the CLI gets these permissions.

| Flag | Adds | For |
| --- | --- | --- |
| `--manage-users` | `manage_users` | Inviting app users, suspending, changing the Signup Policy |
| `--export-data` | `export_data` | Exporting live data |

### Sign in through the browser

With `--browser`, login prints an address and opens it in the system browser, unless `--no-open`.

1. The owner opens the address in a browser on the same machine.
2. The owner signs in and allows access within 5 minutes.
3. The browser hands the code to a port on `127.0.0.1` that login listens on.
4. Login trades the code for the token with PKCE.

Neither the password nor the token passes through the terminal, so an agent can run login and hand the address to the owner.

It saves the same 24-hour token as a password login, one hour on an installation that signs owners in through Clerk. When that token expires, the installation answers when it expired and that `login --browser` gets a new one.

### Sign in with a password

Without `--browser`, login reads `KONAE_EMAIL` and `KONAE_PASSWORD`. When one is unset and the command runs in a terminal, it asks for it and does not echo the password. Without a terminal it refuses, so a script sets both.

It saves a 24-hour token with `read`, `write` and `publish`.

To create the account in the same step, add `KONAE_INVITATION_CODE`, the code the operator issued. For an installation's first owner, add `KONAE_SETUP_KEY` instead.

On a Kernel that verifies email, creating the account sends a link. `--verify-from` reads that link from a development mailbox on this machine. It works only with a Kernel on `localhost` or `127.0.0.1`.

### Longer tokens

`token_create` makes a token of up to 30 days. Only an owner's browser session may call it, so the saved token cannot. The owner sign-in page at `/_konae/owner/login` calls it for you and offers 1, 7 or 30 days. Put such a token in `KONAE_MCP_TOKEN`, which overrides the credentials file.

## publish

```sh
bun run konae -- publish --dir ./my-app [--url <installation URL>] [--confirm-schema <confirmation>]
```

Publishes to `--url` or the installation `login` saved. On an installation with managed builds, run `konae build --remote` first. Use `project_build_review` to open the result and exercise the page and Functions. Pass the reviewed reference and digest to publish.

```sh
konae publish --dir ./my-app --url <installation> \
  --build-ref <reference> --reviewed-artifact-digest <sha256>
```

An installation with managed builds disabled accepts the current `app/` sources and client artifacts. `publish` builds a standard app in the same guest as `konae build` and sends those files. When the last `konae build` or `publish` used the same sources, settings and toolchain, it sends that build again. A build in the guest needs `app/package-lock.json` when the app declares npm dependencies, and TypeScript options in `app/tsconfig.json`. An app with its own recipe uses the `dist/` already produced by `konae build`. [Build and publish](reference/projects-and-releases.md#build-and-publish)

Set each signing secret with [`secret set`](#secret) first, because a release that signs with an unset secret is refused.

On a first release it installs `signupPolicy`. It prints the generated address the release fixes, from `release_plan`, before it applies.

**Schema changes.** The Kernel changes the published database to what `schema.sql` states. A new table, column or index applies. When the change drops a table or a column, or changes a column's type, `publish` prints what it loses, the statements and the plan's confirmation, then asks.

When a change needs confirmation and there is no terminal, run again with the printed `--confirm-schema` value. The value works while the schema change has the same confirmation. If the reply to a managed publish is lost, repeat the command with the same build reference and digest to recover the receipt. For client artifact publishing, the CLI records the plan in `.konae/release-plan.json`. Use `konae tool release_read '{"projectId":"<project>","planId":"<plan>"}'` with this folder's credential to read the receipt when the original command cannot verify it.

**Data.** `publish` applies the schema change to the rows currently on the Deployment. It never uploads local `data/`. Use `konae push --yes` only when the owner explicitly wants to replace published data with the folder's data after a backup.

### Publish static assets

Put files that ship with the app in `assets/` next to `app/`. Use the Files module for uploads that people make while using the app. Each static asset follows the page's access rules, even when Files is off.

For example, to publish a recording with a lesson, copy it into the app folder.

```sh
mkdir -p ./my-app/assets/audio
cp lesson.ogg ./my-app/assets/audio/
```

An HTML page on the app's hostname can play it directly.

```html
<audio controls src="/assets/audio/lesson.ogg"></audio>
```

For an app at a path address, use a relative URL such as `assets/audio/lesson.ogg` from the start page so the browser keeps the app's path prefix.

For a local build, run `konae publish --dir ./my-app --plan` to check the file count and total bytes, then publish as usual. On a managed installation, `konae build --remote` uploads the files before review. Open the review URL and play the recording there. Changing the folder requires a new build and review.

| Local folder at publication | Effect on the published app |
| --- | --- |
| No `assets/` directory | Keeps the published files |
| `assets/` contains files | Replaces the set, reusing unchanged files at the same paths |
| Empty `assets/` directory | Removes all static assets |

Konae checks static HTML and CSS references against the files in the release. Remove references before deleting a file. A refused release leaves the current version in place.

The folder can contain [up to 50,000 regular files totaling 256 MiB](./limits.md#sources-transfers-and-publishing), separate from the 16 MiB build limit. Keep HTML, CSS, JavaScript and WebAssembly in the build. Avoid hidden paths, symbolic links, names that differ only by case and paths already in `dist/assets/`. See the [MCP upload format](./mcp-tools.md#publish-static-assets) for scripted releases.

## pull

```sh
konae pull --dir ./my-app [--data-only] [--url <installation URL>]
```

Downloads the saved `app/` sources, the published `assets/`, `dist/` and any `server/` bundles, settings, and app data into `.konae/pull/`. The saved sources can be ahead of the publication. Pull needs `export_data` and leaves the publication in place.

A clean pull installs `app/`, `assets/` and `konae.json`, and keeps `dist/` staged. The revision it records is scoped to this installation and project.

**When local edits differ.** If local sources, assets or settings differ from their last recorded values, pull stages the incoming app, artifact and settings and keeps local edits. To take the incoming app:

1. Back up local `app/`, `assets/` and `konae.json`.
2. Copy the staged app, assets and settings into place unchanged.
3. Pull again to record the observed revision.
4. Reapply or merge the saved local edits, before publishing.

[Export and import](./reference/export-and-import.md#export-and-import-an-app) gives a concrete staged-file recovery path and explains the separate data import.

**What a pending pull blocks.** A pending source revision blocks `publish`. Pending pulled data separately blocks `push` until `dev --reset` imports it after a backup. The source folder can be ahead of the applied rules in `konae.json.released`.

**`pull --data-only`.** It refreshes the data snapshot and keeps local `app/`, `assets/`, `konae.json` and the recorded source baseline. The downloaded snapshot stays under `.konae/pull/`. `dev --reset` imports it into `data/` after a backup. `rehearse` checks the snapshot without changing local `data/`.

## rehearse

```sh
bun run konae -- rehearse --dir ./my-app [--confirm-schema <confirmation>]
```

Builds a fresh `dist/` from the current `app/`, then asks a scratch Kernel to import the immutable data snapshot under `.konae/pull/`. It checks the import against the candidate sources and settings, reports candidate and baseline source digests, and deletes the scratch folder.

It does not read hand-fixed local `data/` or change the published app.

A schema refusal may name a confirmation for this snapshot. Pass that value with `--confirm-schema`. The later production plan can name a different confirmation, because it reads the current published rows.

## schema fingerprint

```sh
konae schema fingerprint --dir ./my-app [--data] [--json]
```

Prints `sha256:<64 lowercase hex characters>` for `app/schema.sql`. It does not start the app or create `.konae/`.

Add `--data` to read `data/database.sqlite` read-only instead. Add `--json` to return `{ "fingerprint": "sha256:<64 lowercase hex characters>", "source": "schema" | "data" }`.

The Kernel command accepts a direct path: `kernel schema fingerprint --schema <path>` or `kernel schema fingerprint --database <path>`.

[Schema transformations](./guides/schema-transformations.md) explains how to fingerprint each schema and record an explicit transition chain.

## push

```sh
konae push --dir ./my-app [--url <installation URL>] [--yes] [--confirm-schema <confirmation>]
```

Replaces the published app's data with the folder's `data/`, never `.konae/pull/data`. Rows are never merged. It needs `publish`.

It goes through `project_import` with `replace` set to `data`. It is the same import `kernel import` runs on a folder, aimed at the app's own Deployment. If a pull is pending, push refuses until `dev --reset` imports the pulled data. [Bring existing data](./guides/bring-existing-data.md) says how to write `data/` from another source.

**Without `--yes`.** It prints the rows of each table here against the published rows, and what happens to accounts, files and Usage. It sends nothing.

**With `--yes`.** It runs these steps:

1. puts the app in maintenance, unless it already was;
2. uploads each part in the block size `transfer_begin` answers;
3. runs `project_import`, which backs up the published data first;
4. reads back the backup with `list-backups` and the published row counts with `database_execute` `inspect`;
5. takes the app out of maintenance, also when a step fails or you press Ctrl-C, unless it was in maintenance before `push` began.

It prints the backup's id. `database_execute` with `operation` `restore-backup` and that `backupId` brings the published data back.

When the published schema would drop a column or a table that `data/` holds, nothing changes. `push` prints the plan and its confirmation, and `--confirm-schema` with that confirmation applies it.

### What push sends

| Part | When it goes | When it is absent |
| --- | --- | --- |
| `database.sqlite` | Always | |
| `identity.sqlite` | When present | The published accounts stay |
| `data/files` | When that folder exists | The published files stay |
| `usage.sqlite` | When present | The published Usage and Signals are removed, as any import does |
| `secrets.sqlite` | Never | |

It copies each SQLite file with `VACUUM INTO`, so rows a running `dev` still holds in the write-ahead log go too. It builds the files archive itself, with `index.json` first and each blob in index order. Nothing else in `data/files` goes with it, such as a `._index.json` that macOS leaves.

### File checks before sending

Before it sends anything, `push` reads the installation's file limits from `platform_describe` and checks `data/files/index.json` against them.

- Every listed file needs its `<id>.blob` beside the index, at the indexed size.
- No file may pass the per-file limit, 2 MiB unless the operator raised `KONAE_FILE_MAX_BYTES`.
- All files together may not pass the quota, 20 MiB unless the operator raised `KONAE_FILES_QUOTA_BYTES`.
- A file with an `ownerId` must name an account in `identity.sqlite`.

A refusal names the largest offending file and the totals.

## export

```sh
bun run konae -- export --dir ./my-app --out <empty folder> [--with-data]
```

Writes the app folder into an empty folder: `konae.json`, `app/`, optional `assets/`, a current `dist/` and the files `init` writes. It builds a standard app in the guest when `dist/` is behind, as `publish` does. Secrets and `.konae/` never go with it.

`--with-data` adds the published app's `data/` from `project_export`. It needs a credential from `login --export-data`.

## domain

```sh
bun run konae -- domain [--dir <folder>] [--deployment <id>] [--set <hostname> | --clear] [--url <installation URL>]
```

Shows, sets or clears the app's custom domain.

1. `--set` prints the TXT record that proves you control the hostname.
2. Add the record at your DNS provider.
3. Run the command again once the record is there.

Without `--deployment`, it uses the `id` in the `konae.json` of `--dir`, which is the Deployment's ID. It talks to `--url` or the installation `login` saved, as `publish` does, with the token from `<folder>/.konae/credentials.json` or `KONAE_MCP_TOKEN`.

A hostname under the installation's app suffix is refused. Move the generated hostname with `hostname` instead.

## hostname

```sh
bun run konae -- hostname [--dir <folder>] [--deployment <id>] [--set <name>] [--url <installation URL>]
```

Prints the generated address Konae gave the app. With `--set` it moves the address to `<name>.<app suffix>` through `hostname_set`.

Without `--deployment`, it uses the `id` in the `konae.json` of `--dir`, as `domain` does. The old name redirects to the new one and stays the app's. The command prints the Google callback to register, and the Kernel's refusal as it comes. [Give the app an address](./guides/give-the-app-an-address.md#move-the-generated-hostname) has the rules.

## secret

```sh
openssl rand -hex 32 | bun run konae -- secret set <name> --dir <folder> [--use route|call|google] [--url <installation URL>]
bun run konae -- secret list --dir <folder> [--url <installation URL>]
```

`secret set` sets one of the project's secrets through `secret_set`. It reads the value from stdin, without the final line break. The value never sits in argv, shell history or an agent's transcript.

- On a terminal it asks for the value and does not show it.
- An empty value sets nothing.
- After the write it reads the name back with `secrets_list` and prints its use and time.
- `google_client_id` and `google_client_secret` take use `google`, which is their default. Any other name defaults to `route`.

`secret list` prints each name and use, never a value.

## tool

```sh
bun run konae -- tool <name> ['<json arguments>'] [--stdin <key>] [--dir <folder>] [--url <installation URL>]
```

Calls one tool of the owner's MCP and prints its answer as JSON. [MCP tools and guide topics](./mcp-tools.md) lists the tools, and `tool session_inspect` shows what this credential may call.

```sh
bun run konae -- tool session_inspect --dir ./my-app
```

The arguments are one JSON object and default to `{}`. `--stdin <key>` reads that one argument from standard input, without its final line break. A secret's value then stays off the command line and out of the shell history.

It talks to `--url` or the installation `login` saved, as `publish` does, with the token from `<folder>/.konae/credentials.json` or `KONAE_MCP_TOKEN`. When the tool refuses, it prints the tool's own words and exits with 1.

## konae.json

`init` writes `konae.json`, and the Kernel reads it wherever it serves the folder. These are the fields and what `publish` does with each.

| Field | `publish` reads it | Changed later by |
| --- | --- | --- |
| `id` | Every time. It names the project and its Deployment. | No tool. |
| `name`, `slug`, `manifest` | Every time, as the project's record. | Edit the file and publish. The hostname is not in this file. `hostname_set` moves it. |
| `visibility` | Every time, with the release plan. A publish can make a public app private. It never opens a private app, and warns instead. | `module_set` on `auth` with the `visibility` option, or **Settings > Access > Rules**. Both [apply at once](./accounts-and-access.md#make-the-app-private-or-public). |
| `signupPolicy` | On the first release only. A later publish that names another policy warns and changes nothing. | `module_set` on `auth` |
| `contactEmail` | On the first release only. Later publishes keep the Deployment's address and warn when the folder names another one. | `contact_email_set` |
| `signInMethods` | On the first release only. Later publishes keep the Deployment's methods. | `module_set` on `auth` |
| `kernel` | Never. It is the version of the Kernel that wrote the file. | The Kernel. |

## For people who change Konae

- The CLI is built from `scripts/konae.ts`.
- The server binary is `kernel-rs/konae`. Under `bun run dev:local` it runs as `kernel-rs/target/debug/konae`.
- From a checkout, `dev` runs `kernel-rs/target/debug/kernel`.

## Read next

- [Edit files with the CLI](./guides/edit-files-with-the-cli.md)
- [Take the app elsewhere](./guides/take-the-app-elsewhere.md)
- [MCP tools and guide topics](./mcp-tools.md)

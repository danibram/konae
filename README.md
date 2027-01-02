# Konae

Konae is an open-source platform for building small web apps for a group, such as a sign-up sheet, a room booking app, a stock list or a members' area. Each app has its own web address, SQLite database and accounts.

Describe your app to the build agent in the editor, or work on its files with the `konae` command. Both paths use the same app folder. To move it to another server, export the folder with its accounts, data and access rules.

## Try it, use it or host it

| To | Do this | You need |
| --- | --- | --- |
| Try an app on your computer | [Make a first app from a folder](#make-a-first-app-from-a-folder) with `konae init` and `konae dev` | The CLI from a release. No account, Bun or Rust. |
| Make apps on konae.es | [Request an invitation](https://konae.app/p/invitation/), create your owner account with its code, then [make a first app in the editor](#make-a-first-app-in-the-editor) at `https://app.konae.es` | An invitation code. Only the build agent needs a model API key. |
| Run your own installation | [Run it in Docker](#run-it-in-docker) | Docker |
| Work on Konae itself | [Run it from a checkout](#run-it-locally) | Bun and Rust |

## Words you need first

| Word | What it is |
| --- | --- |
| Editor | The web page where an owner makes and manages apps. Its build agent turns plain words into the app's files, with a model key the owner brings. |
| CLI | The `konae` command. It creates an app folder, runs it on your computer and publishes it. |
| Kernel | The server that runs apps. It serves the pages, answers the Server Actions and keeps each app's accounts and data. It runs inside Konae, or alone as the `kernel` binary. |
| Installation | One running Konae: the editor, its Kernel and the data of its apps. konae.es runs one, and you can run your own. |
| Owner | A person with a Konae account on an installation. An owner makes, publishes and exports apps. |
| App user | A person with an account in one app. The account lives in the app's folder, so it moves with the app. An app folder carries no owner. |

## Where the data and the permissions come from

The app's files define the database structure and access rules. The Kernel enforces those rules.

- `app/schema.sql` declares the tables. At publish the Kernel changes the app's own SQLite database to match, and asks before a change deletes a table or a column.
- `app/actions.json` defines the named Server Actions a page can call to read or write rows. Each action declares its SQL and who may call it. On a public app, an `anonymous` action can accept calls from a signed-out visitor. An `authenticated` action requires an app account.
- `konae.json` sets the app's visibility, which controls who can open it. The owner can also [make a published app private or public](./docs/accounts-and-access.md#make-the-app-private-or-public) without a deploy, and a publish never opens a private one. The Signup Policy controls who can create an app account.

An app that needs administrators keeps a role column in its own table and checks it in the action's SQL. [Accounts and access](./docs/accounts-and-access.md) has the details.

## How it fits together

The editor checks your proposal before **Apply**. The editor and CLI both publish through the owner's MCP endpoint at `/mcp`. External agents can use that endpoint too.

```mermaid
flowchart TB
  E["Editor<br/>Describe the app"] -->|Deploy| K["The Kernel checks<br/>the app's rules"]
  C["CLI<br/>Edit the files"] -->|konae publish| K
  K -->|Checks pass| A["Published app"]
  A -->|Share the URL| U["People use<br/>the app"]
  A -->|Export with data| F["Run the folder<br/>on another server"]
```

The Kernel checks the app's rules when you publish and when you open the folder elsewhere. The app's accounts move with the folder. Owner accounts stay on the original installation. See [Preview and Deployment differences](./docs/divergences.md).

## Make a first app from a folder

`konae init` and `konae dev` need no account or installation. [Download and verify the CLI for your computer](./docs/guides/edit-files-with-the-cli.md#before-you-start), then run:

```sh
konae init --dir /tmp/my-list --name "My list" --template tasks
konae dev --dir /tmp/my-list
```

Open the address that `dev` prints, normally `http://my-list.localhost:8796`. Add "Tent" to the list and reload the page. You should still see the item. When you edit a file in `app/`, `dev` rebuilds the app and restarts the server.

The `tasks` template lets anyone with the link edit the list. For private notes with invitation-only accounts, omit `--template tasks`.

The CLI downloads the matching Kernel and verifies it against `SHA256SUMS`. Set `KONAE_KERNEL_BIN` to use a local binary. See [Build recipes](./docs/cli.md#build) for npm packages and custom builds.

### Publish to an installation

Stop `dev` with Ctrl+C or open a second terminal. Sign in with an owner account at your editor's address. This example requests permission to manage app users and export data so you can follow the export steps below.

```sh
konae login --browser --dir /tmp/my-list --url https://app.konae.es --manage-users --export-data
```

If your installation uses managed builds, [build and review the app before publishing](./docs/cli.md#publish). Otherwise, run the following command.

```sh
konae publish --dir /tmp/my-list
```

Open the address that `publish` prints. Add an item and reload the page. The published list has its own rows. `publish` sends your files and leaves local test rows on your computer. You can now open the same project in the editor.

### Work with a published app

Run these commands from the app folder or add `--dir /tmp/my-list`.

| Task | Command |
| --- | --- |
| Change the generated address | `konae hostname --set <name>` |
| Store a secret from standard input | `konae secret set <name>` |
| [Test a change against published rows](./docs/guides/rehearse-locally.md) | Start with `konae pull --data-only`, then follow the guide to reset and rehearse locally. |
| [Replace published data](./docs/cli.md#push) | Run `konae push` to preview the changes. Only `konae push --yes` backs up and replaces the published data. |

See [CLI login options](./docs/guides/edit-files-with-the-cli.md#more-on-each-step) for password login, setup keys and invitations.

### Calling the Kernel from a page

The `tasks` template declares these actions in `app/actions.json`. Call them from the page with the built-in SDK.

```js
await miniapp.actions.call("tasks.create", { title: "Tent" });
const rows = await miniapp.actions.call("tasks.list");
```

## Make a first app in the editor

1. Sign in as an owner and press **New project**.
2. Under **What should it do?**, describe your app and press **Create**. You can also choose **Start from a template instead** and try **Shared list** without a model key.
3. For a written request, press **Connect a model**. Enter an Anthropic, OpenAI or OpenRouter API key. Press **Save**, then **Send**. The key stays in your browser and your provider bills you directly.
4. Try the app in **Preview**. If the agent proposed a change, press **Apply** to keep it.
5. Press **Deploy**, choose who can open the app and confirm. Open the published address and try the app there.

[First app from the editor](./docs/guides/first-app-from-the-editor.md) walks through every step.

## Take the app to another machine

Export carries the app folder with its accounts, data and rules. In the editor, choose **Settings > Move the app > Export** to download a tar archive. From the CLI, run the following command.

```sh
konae export --dir /tmp/my-list --out /tmp/my-list-export --with-data
```

Export before you [delete a project](./docs/reference/projects-and-releases.md#delete-a-project). Deletion closes the app to everyone, including you. The installation retains the stored data.

Keep the export private. It contains the app's data and password hashes. Choose how you want to open it.

| Goal | Next step |
| --- | --- |
| Test source changes locally | Run `konae dev --dir /tmp/my-list-export` on a working copy. It rebuilds from `app/`. |
| Run the published build | [Start Docker Compose](./docs/guides/take-the-app-elsewhere.md#in-a-container) or [run the standalone Kernel](./docs/guides/take-the-app-elsewhere.md#on-this-machine). |
| Manage the app on another installation | [Import the folder into Konae](./docs/guides/take-the-app-elsewhere.md#import-on-the-destination). |

To run the published build from a Konae checkout, put the exported folder under `apps/<id>/`. The ID comes from `konae.json`.

```sh
cargo build --manifest-path kernel-rs/Cargo.toml --bin kernel
mkdir -p /tmp/kernel-data/apps
cp -R /tmp/my-list-export "/tmp/kernel-data/apps/$(bun -e 'console.log(require("/tmp/my-list-export/konae.json").id)')"
KONAE_DATA_DIR=/tmp/kernel-data KONAE_PUBLIC_ORIGIN=http://localhost:8787 kernel-rs/target/debug/kernel
```

Open the address the Kernel prints. Check that the item you saved in the published list appears. For an app with accounts, sign in as an existing user. If the hostname changes, follow [Moving passkeys](./docs/reference/export-and-import.md#moving-passkeys). Configure Google sign-in and service secrets again on the destination. The exported folder's `AGENTS.md` lists the commands for managing users, keys and secrets.

## Run it in Docker

The published image carries Konae, its Kernel and the editor, so a machine with Docker needs no Bun, Rust or checkout. Replace `your-setup-key` with a long random key of your own before running this command. You will use it to create the first owner.

```sh
docker run -d --name konae -p 127.0.0.1:8787:8787 -v konae-data:/data \
  -e KONAE_SETUP_KEY='your-setup-key' -e KONAE_PUBLIC_ORIGIN=http://localhost:8787 \
  ghcr.io/danibram/konae:latest
```

Open [http://localhost:8787](http://localhost:8787), press **Create owner account** and enter that setup key.

- **Version tag.** Pin the [release tag](./docs/releasing.md) you tested on a long-running server. Images ship for `linux/amd64` and `linux/arm64`.
- **Persistence.** Keep the `konae-data` volume across [upgrades](./docs/operate.md#verify-an-upgrade). SQLite runs locally even with [installation storage in S3](./docs/operate.md#installation-storage-in-s3).
- **Email.** Without `KONAE_MAIL_TRANSPORT`, the container refuses app invitations; set `KONAE_MAIL_TRANSPORT=development` to write links to `mailbox.jsonl` in the volume.
- **Public access.** Before exposing the installation, configure a domain, a TLS proxy and email as [Operate an installation](./docs/operate.md#before-a-kernel-is-reachable) describes.

### Protect the installation

With [synchronous S3 storage](./docs/operate.md#installation-storage-in-s3), the Kernel confirms writes in the bucket. A new installation keeps one folder per app and records [restore points](./docs/operate.md#restore-points-in-the-bucket) there. Upgrading an older installation preserves its layout until you [convert it](./docs/operate.md#move-an-installation-to-one-folder-per-app).

Keep a copy on another disk in case you lose the bucket. [Choose a recovery path](./docs/reference/store-inventory.md#which-operation-to-run) to recover a lost volume, undo a change or move an app.

## Run it locally

This path is for work on Konae itself. For the code behind each product job, start with the [domain map](./docs/architecture.md#domain-map).

The editor lives in `src/`. The `konae` binary in `kernel-rs/konae` serves the built editor next to the owner's MCP. The Kernel is a Rust library and the `kernel` binary in `kernel-rs/kernel`. The `konae` CLI is `scripts/konae.ts`.

| Path | Needs |
| --- | --- |
| The editor, `bun run dev:local` | [Bun](https://bun.sh) 1.3 or newer, and a Rust toolchain with Cargo 1.91 or newer. The Docker images pin Bun 1.3.11. |
| The CLI from the checkout | `bun run konae -- <command>`. `bun run scripts/build-konae-binary.ts` compiles it to `out/konae-<version>-<os>-<arch>`, which runs without Bun or Rust. |
| The local Compose stack | Docker with Compose. |
| The tests | Google Chrome for the Playwright suites, which run with `channel: "chrome"`, and Docker for the S3 store. |

```bash
git clone https://github.com/danibram/konae
cd konae
bun install
bun run dev:local
```

`dev:local` compiles and starts Konae, with its Kernel, on port `8790` and the editor on port `4173`. `KONAE_KERNEL_PORT` and `KONAE_EDITOR_PORT` change the ports. Open [http://localhost:4173](http://localhost:4173). The editor signs you in as `dev@konae.local` and opens Projects. An existing owner session stays signed in. The development owner's generated credentials stay in `data/kernel-local/.env.dev-owner`, which Vite refuses to serve. Automatic sign-in requires the editor and Kernel on loopback. Run `KONAE_DEV_AUTO_LOGIN=0 bun run dev:local` to test signup and manual sign-in. [Login details](./docs/guides/edit-files-with-the-cli.md#more-on-each-step)

Local data stays under `data/kernel-local`, and `KONAE_DATA_DIR` moves it. Nothing sends real email locally. Account links and invitations land in `data/kernel-local/mailbox.jsonl`, and an app invitation also hands its link to the owner who sent it.

The [Rust workspace](./kernel-rs/Cargo.toml) disables debug information in development and test builds. This reduces the disk space used by debug artifacts on macOS.

`scripts/dev-compose.sh up --build` builds the StarlingMonkey runner and the Wasm preparer, then starts the stack with a gateway and S3 store at [http://app.localhost:8080](http://app.localhost:8080). Plain `docker compose up` refuses to start without the runner hashes that script sets. [Operate an installation](./docs/operate.md) covers the stack, environment variables, copies, restores, and email.

## Documentation

The documentation is markdown under [`docs/`](./docs/README.md). The docs site is itself a Konae app, [`examples/site`](./examples/site/README.md), published under `/docs/` beside the home page.

| To | Read |
| --- | --- |
| See every capability at a glance | [What Konae offers](./docs/what-konae-offers.md), [Concepts](./docs/concepts.md) |
| Write an app | [The Capsule](./docs/capsule.md), [Server Actions](./docs/server-actions.md), [Server functions](./docs/functions.md), [the SDK](./docs/sdk.md) |
| Decide who gets in | [Accounts and access](./docs/accounts-and-access.md) |
| Do one task | The guides in [`docs/guides/`](./docs/guides/) |
| Monitor activity and signals | [Usage and Signals](./docs/reference/usage-and-signals.md) |
| Drive it from an agent or a script | [MCP tools](./docs/mcp-tools.md), [the reference](./docs/reference/README.md), [the walkthrough](./docs/mcp-walkthrough.md), [the CLI](./docs/cli.md) |
| Know the numbers and the gaps | [Limits](./docs/limits.md), [Named divergences](./docs/divergences.md) |
| Operate a server | [Operate an installation](./docs/operate.md), [Releasing](./docs/releasing.md), [the architecture](./docs/architecture.md) |
| See why it is built this way | [The decision records](./docs/adr/README.md) |

`CONTEXT.md` holds the project's language, and `AGENTS.md` the rules for agents that work on this repository.

## Examples

- [`examples/showcase`](./examples/showcase/README.md) has six complete apps, each with a replay that publishes it and runs every flow. `starter` is the one to copy first.
- [`examples/product-fit`](./examples/product-fit/README.md) has eight smaller apps and a smoke run.
- [`examples/probes`](./examples/probes/README.md) has small Capsules that each prove one capability.
- [`examples/site`](./examples/site/README.md) is the home, the docs, `llms.txt` and the legal pages in one app.
- [`examples/invitation`](./examples/invitation/README.md) is the public form where a visitor asks the operator for an invitation code, at `<domain>/p/invitation/`.
- [`examples/architecture-map`](./examples/architecture-map/README.md) is a map of the system.

## Tests

```bash
cargo test --manifest-path kernel-rs/Cargo.toml
bun run build
bun run test
bun run test:contracts
bun run test:e2e
# Needs the Docker stack
bun run test:e2e:rustfs
```

Run `bun run test` for the default Bun suite. To check one file, run `bun run test tests/import.integration.test.ts`. Passing a filter or flag keeps Bun in one process.

On Apple silicon, run `bun run test:all` for every Bun test. It runs the guest files with Bun 1.5, the copy tests against a private RustFS bucket, and the managed release tests with Wasm in Linux. The other files run locally. With at least four available CPUs and 8 GiB of RAM, Bun builds the local Kernel alongside the guest and Linux tests. The command checks the reports for skipped tests and missing or repeated files. Cargo tests and Playwright have separate commands.

Start the [Podman machine](tests/managed-build/linux-run.md) first. You need the usual local test tools, Git, Python 3, jq and access to the npm registry. The first run downloads RustFS and its client, checks their hashes and caches them under `KONAE_CACHE_DIR`. The process deletes the bucket and temporary credentials on exit. The Linux tests reuse Podman's Cargo caches and leave the machine running.

Bun runs the local integration tests by default. To run only those tests, use `bun run test scripts/*.integration.test.ts`. Cargo builds the owner server and the standalone Kernel from the checkout. To test prebuilt binaries, set `KONAE_KERNEL_BIN` for the standalone Kernel and `KONAE_OWNER_BIN` for the owner server. The Documents test needs `typst` on your path. The FTPS test needs `curl` and `openssl`. Bun skips those tests when their tools are missing.

On machines with at least four available CPUs and 8 GiB of RAM, Bun runs `tests/` alongside the rest of the suite. With at least eight CPUs and 16 GiB, Bun groups the CLI export tests with the local integrations and splits `tests/` into three groups. All groups share one Cargo build. Each group prints its own summary. Setting a `KONAE_*_PORT` override keeps the integrations together so two groups cannot claim the same port.

Run `bun run format:rust` before you commit Rust. It formats every tracked Rust file with the settings in `rustfmt.toml` and the pinned toolchain. Each `vendor` folder turns formatting off. Pull requests run `bun run format:rust --check` and `bun run lint:rust`, which fails on any Clippy warning. Some code builds on Linux only, so on a Mac also run `bun run lint:rust --target x86_64-unknown-linux-musl` and do not apply `--fix` without that check. If you have not installed them, run `rustup component add rustfmt clippy --toolchain 1.91.0`. If you change a source of the SQL checker, run `scripts/render-sql-checks.sh` after formatting. To skip the commit that formatted every Rust file in `git blame`, run `git config blame.ignoreRevsFile .git-blame-ignore-revs`.

`bun run test:contracts` runs the Bun contract tests while TypeScript checks the editor and Cargo checks the Kernel. TypeScript reuses its previous results for unchanged files.

`bun run test:e2e` and `bun run test:e2e:local` run the same editor tests. Playwright uses two workers with at least four available CPUs and 8 GiB of RAM, and one otherwise. Run `bun run test:e2e --workers=1` to run the tests in sequence.

Run `bun run test:guest` to include the guest builds that the default suite skips. Bun 1.5.0 compiles one temporary CLI and runs the tests. The command verifies the Linux toolchain and installs Node and npm in the temporary directory if either is missing. The tests need network access to the npm registry.

Bun distributes the test files across up to three workers. Each worker runs one test at a time.

On Apple silicon, run [`bun run test:managed`](tests/managed-build/linux-run.md) to test publication, app transfers and the editor against a Linux build worker in Podman.

With Bun 1.5, `bun run build:bun` checks types and bundles the editor into `out/editor-bun/`. Set `KONAE_EDITOR_DIR` to that directory to try it locally. Releases still use `bun run build` with TypeScript and Vite.

The local stack and the [recovery tests](./.github/workflows/recovery.yml) use RustFS. Compose starts `rustfs` and `rustfs-init` and creates the `konae` bucket at `http://127.0.0.1:9000`.

For an isolated test on Linux x86-64, Linux ARM64 or Apple silicon, install RustFS and the `mc` client in a temporary directory. The launcher creates an empty bucket with fresh credentials, sets `KONAE_TEST_S3_*` for the command and removes the store on exit.

```bash
lab=$(mktemp -d)
bash tests/smoke/install-rustfs.sh "$lab"
export PATH="$lab:$PATH"
python3 tests/smoke/with-rustfs.py bun test tests/copy-restore.integration.test.ts --timeout 120000
```

## Status

Konae runs as a self-hosted installation. A version tag publishes `ghcr.io/danibram/konae` and `ghcr.io/danibram/konae-kernel`. [Releasing](./docs/releasing.md) is the cut process, and [CHANGELOG.md](./CHANGELOG.md) lists what each release holds. These are still missing:

- A production recipe. The repository ships a local stack, and [Operate an installation](./docs/operate.md#before-a-kernel-is-reachable) lists what an operator sets, but TLS and the proxy are the operator's own.
- Teams. A project has one owner.
- App release history. A publish replaces the app's built files, with no rollback.
- Quotas shown to owners, alerts and account closing.
- `"access": "granted"` on an action. Both doors refuse it until the Kernel supports deployment grants.

## License

Konae is released under the MIT License. See [LICENSE](./LICENSE).
